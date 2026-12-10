//! Test Every Commit: runs a command on each commit of a branch, in a
//! worktree of Bonsai's own, and shows which commits pass.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use bonsai_git::{
    CancelToken, MOST_COMMITS, Repository, TestCommit, TestEvent, TestOptions, TestOutcome,
    TestRange, TestResult,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

pub enum TestCommitsEvent {
    Done,
}

/// Where a commit stands in this run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowState {
    /// Not tested by this run; maybe an earlier result.
    Idle(Option<TestResult>),
    Waiting,
    Running(String),
    Done(TestResult),
}

#[allow(clippy::struct_excessive_bools)]
pub struct TestCommitsDialog {
    model: Entity<RepositoryModel>,
    base: Entity<InputState>,
    command: Entity<InputState>,
    range: Option<Result<TestRange, SharedString>>,
    rows: Vec<RowState>,
    selected: Option<usize>,
    stop_at_failure: bool,
    merged_in: bool,
    clean_build: bool,
    running: Option<CancelToken>,
    /// The command the current run tests with, as it was when it started.
    run_command: Option<String>,
    /// Whether the commits are being listed, so Run waits for the list.
    loading: bool,
    /// Whether the person picked the commit shown, so the run stops
    /// moving the selection along.
    pinned: bool,
    /// Whether a test copy exists to remove.
    has_worktree: bool,
    /// Where test worktrees go: Bonsai's cache, unless a test says.
    worktree_root: PathBuf,
    error: Option<SharedString>,
    /// Counts loads, so an older one finishing late is dropped.
    generation: usize,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TestCommitsEvent> for TestCommitsDialog {}

impl Drop for TestCommitsDialog {
    fn drop(&mut self) {
        if let Some(cancel) = self.running.take() {
            cancel.cancel();
        }
    }
}

/// The shell commands run with, as custom commands are.
fn shell() -> Vec<OsString> {
    let (program, flags) = crate::custom_commands::shell();
    std::iter::once(program)
        .chain(flags.iter().map(OsString::from))
        .collect()
}

/// Where the last command typed for a repository is kept: in Bonsai's
/// part of its Git folder, never in its config, which other tools read.
fn command_file(repository: &Repository) -> PathBuf {
    repository.common_dir().join("bonsai").join("test-command")
}

/// How much output the pane shows: the end, where failures are.
const OUTPUT_LINES: usize = 60;

fn last_lines(text: &str) -> String {
    let text = text.trim_end();
    match text
        .char_indices()
        .filter(|(_, ch)| *ch == '\n')
        .nth_back(OUTPUT_LINES - 1)
    {
        Some((at, _)) => format!("…\n{}", &text[at + 1..]),
        None => text.to_owned(),
    }
}

fn duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{}.{} s", seconds, duration.subsec_millis() / 100)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl TestCommitsDialog {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repository = model.read(cx).repository().clone();
        let command_text = std::fs::read_to_string(command_file(&repository))
            .map_or_default(|text| text.trim().to_owned());
        let base = cx.new(|cx| {
            InputState::new(window, cx).placeholder("A branch or commit, such as origin/main")
        });
        let command = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .placeholder("A command, such as cargo test or npm test");
            input.set_value(command_text, window, cx);
            input
        });
        let subscriptions = vec![
            cx.subscribe_in(&base, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.load_soon(cx);
                }
            }),
            cx.subscribe_in(&command, window, |this, _, event, _, cx| match event {
                InputEvent::Change => this.load_soon(cx),
                InputEvent::PressEnter { .. } => this.run(false, cx),
                _ => {}
            }),
            // A commit, checkout or fetch changes what there is to test.
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if matches!(event, RepositoryEvent::SnapshotChanged) {
                    this.load_soon(cx);
                }
            }),
        ];
        let this = Self {
            model,
            base,
            command,
            range: None,
            rows: Vec::new(),
            selected: None,
            stop_at_failure: true,
            merged_in: false,
            clean_build: false,
            running: None,
            run_command: None,
            loading: true,
            pinned: false,
            has_worktree: false,
            worktree_root: crate::session::cache_dir().join("test-worktrees"),
            error: None,
            generation: 0,
            _subscriptions: subscriptions,
        };
        // Finding the branch to test against reads remotes: off the
        // main thread, then listed once it's in the box.
        let task = cx.background_spawn(async move { repository.default_test_base() });
        cx.spawn_in(window, async move |this, cx| {
            let found = task.await.unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                if this.base.read(cx).value().is_empty() && !found.is_empty() {
                    this.base
                        .update(cx, |input, cx| input.set_value(found, window, cx));
                }
                this.load(cx);
            });
        })
        .detach();
        this
    }

    #[must_use]
    pub fn commits(&self) -> &[TestCommit] {
        match &self.range {
            Some(Ok(range)) => &range.commits,
            _ => &[],
        }
    }

    #[must_use]
    pub fn model(&self) -> &Entity<RepositoryModel> {
        &self.model
    }

    #[must_use]
    pub fn rows(&self) -> &[RowState] {
        &self.rows
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn set_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.command
            .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
        self.load(cx);
    }

    pub fn set_base(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.base
            .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
        self.load(cx);
    }

    pub fn set_worktree_root(&mut self, root: PathBuf) {
        self.worktree_root = root;
    }

    pub fn set_stop_at_failure(&mut self, stop: bool, cx: &mut Context<Self>) {
        self.stop_at_failure = stop;
        cx.notify();
    }

    /// Lists the commits again after a pause, so typing doesn't start a
    /// listing per key.
    fn load_soon(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.load(cx);
                }
            });
        })
        .detach();
    }

    fn command_text(&self, cx: &Context<Self>) -> String {
        self.command.read(cx).value().trim().to_owned()
    }

    /// Lists the commits to test and what earlier runs found.
    fn load(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        let repository = self.model.read(cx).repository().clone();
        let base = self.base.read(cx).value().trim().to_owned();
        let command = self.command_text(cx);
        let first_parent = !self.merged_in;
        let worktree = repository.test_worktree_in(&self.worktree_root);
        let task = cx.background_spawn(async move {
            let has_worktree = worktree.join(".git").exists();
            let listed = (|| {
                if base.is_empty() {
                    return Err("Choose what to test against, such as origin/main.".to_owned());
                }
                let range = repository
                    .commits_to_test(&base, "HEAD", first_parent)
                    .map_err(|error| error.to_string())?;
                let cached = if command.is_empty() {
                    vec![None; range.commits.len()]
                } else {
                    repository.cached_test_results(&command, &shell(), &range.commits)
                };
                Ok((range, cached))
            })();
            (listed, has_worktree)
        });
        cx.spawn(async move |this, cx| {
            let (result, has_worktree) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.running.is_some() {
                    return;
                }
                this.loading = false;
                this.has_worktree = has_worktree;
                match result {
                    Ok((range, cached)) => {
                        this.rows = cached.into_iter().map(RowState::Idle).collect();
                        this.range = Some(Ok(range));
                    }
                    Err(error) => {
                        this.rows.clear();
                        this.range = Some(Err(error.into()));
                    }
                }
                this.selected = this.selected.filter(|index| *index < this.rows.len());
                cx.notify();
            });
        })
        .detach();
    }

    /// Tests the listed commits; with `again`, also those an earlier run
    /// has a result for.
    pub fn run(&mut self, again: bool, cx: &mut Context<Self>) {
        let command = self.command_text(cx);
        let commits = self.commits().to_vec();
        if self.running.is_some() || self.loading || command.is_empty() || commits.is_empty() {
            return;
        }
        let repository = self.model.read(cx).repository().clone();
        let file = command_file(&repository);
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&file, &command);
        let options = TestOptions {
            shell: shell(),
            worktree: repository.test_worktree_in(&self.worktree_root),
            stop_at_failure: self.stop_at_failure,
            retest: again,
            clean_build: self.clean_build,
        };
        let cancel = CancelToken::new();
        self.running = Some(cancel.clone());
        self.run_command = Some(command.clone());
        self.has_worktree = true;
        self.error = None;
        self.rows = vec![RowState::Waiting; commits.len()];
        self.selected = None;
        self.pinned = false;
        let (sender, mut receiver) = mpsc::unbounded();
        cx.background_spawn(async move {
            let events = sender.clone();
            let result = repository.test_commits(
                &commits,
                &command,
                &options,
                &|event| {
                    let _ = events.unbounded_send(Ok(event));
                },
                &cancel,
            );
            let _ = sender.unbounded_send(Err(result.err()));
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(message) = receiver.next().await {
                let Ok(()) = this.update(cx, |this, cx| this.receive(message, cx)) else {
                    return;
                };
            }
        })
        .detach();
        cx.notify();
    }

    fn receive(
        &mut self,
        message: Result<TestEvent, Option<bonsai_git::Error>>,
        cx: &mut Context<Self>,
    ) {
        match message {
            Ok(TestEvent::Started(index)) => {
                if let Some(row) = self.rows.get_mut(index) {
                    *row = RowState::Running(String::new());
                }
                // Follow the commit being tested, unless a failure is shown.
                if self.following() {
                    self.selected = Some(index);
                }
            }
            Ok(TestEvent::Output(index, text)) => {
                if let Some(row) = self.rows.get_mut(index) {
                    *row = RowState::Running(text);
                }
            }
            Ok(TestEvent::Finished(index, result)) => {
                let failed = matches!(
                    result.outcome,
                    TestOutcome::Failed(_) | TestOutcome::NotCheckedOut
                );
                if let Some(row) = self.rows.get_mut(index) {
                    *row = RowState::Done(result);
                }
                if failed && self.following() {
                    self.selected = Some(index);
                }
            }
            Err(error) => {
                self.running = None;
                self.error = error
                    .filter(|error| !matches!(error, bonsai_git::Error::Cancelled))
                    .map(|error| error.to_string().into());
                // Commits the run didn't reach keep earlier results.
                let repository = self.model.read(cx).repository().clone();
                let command = self.run_command.take().unwrap_or_default();
                let cached = repository.cached_test_results(&command, &shell(), self.commits());
                for (row, cached) in self.rows.iter_mut().zip(cached) {
                    if matches!(row, RowState::Waiting | RowState::Running(_)) {
                        *row = RowState::Idle(cached);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Whether the output shown follows the run, rather than a commit the
    /// person picked that already failed.
    fn following(&self) -> bool {
        !self.pinned
            && self.selected.is_none_or(|selected| {
                !matches!(
                    self.rows.get(selected),
                    Some(RowState::Done(TestResult {
                        outcome: TestOutcome::Failed(_) | TestOutcome::NotCheckedOut,
                        ..
                    }))
                )
            })
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.running {
            cancel.cancel();
        }
        cx.notify();
    }

    /// Deletes the test worktree and every result kept.
    fn remove_worktree(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let repository = self.model.read(cx).repository().clone();
        let path = repository.test_worktree_in(&self.worktree_root);
        let task = cx.background_spawn(async move { repository.remove_test_worktree(&path) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.error = result.err().map(|error| error.to_string().into());
                this.load(cx);
            });
        })
        .detach();
    }
}

impl Render for TestCommitsDialog {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let muted = c.muted_foreground;
        let running = self.running.is_some();
        let commits = self.commits().to_vec();
        let command_typed = !self.command_text(cx).is_empty();
        let summary = match &self.range {
            None => "Listing commits…".to_owned(),
            Some(Err(error)) => error.to_string(),
            Some(_) if self.loading && self.rows.is_empty() => "Listing commits…".to_owned(),
            Some(Ok(range)) if range.commits.is_empty() => {
                "No commits to test: the branch has nothing that isn't in the base.".to_owned()
            }
            Some(Ok(range)) => {
                let mut text = if range.total > range.commits.len() {
                    format!(
                        "Tests the newest {} of {} commits, oldest first.",
                        MOST_COMMITS, range.total
                    )
                } else if range.total == 1 {
                    "1 commit.".to_owned()
                } else {
                    format!("{} commits, oldest first.", range.total)
                };
                let (mut passed, mut failed, mut skipped) = (0, 0, 0);
                for row in &self.rows {
                    if let RowState::Done(result) | RowState::Idle(Some(result)) = row {
                        match result.outcome {
                            TestOutcome::Passed => passed += 1,
                            TestOutcome::Failed(_) | TestOutcome::NotCheckedOut => failed += 1,
                            TestOutcome::Skipped => skipped += 1,
                        }
                    }
                }
                if passed + failed + skipped > 0 {
                    let _ = write!(text, " {passed} passed, {failed} failed");
                    if skipped > 0 {
                        let _ = write!(text, ", {skipped} skipped");
                    }
                    text.push('.');
                }
                text
            }
        };
        let rows = commits.iter().enumerate().map(|(index, commit)| {
            let state = self
                .rows
                .get(index)
                .cloned()
                .unwrap_or(RowState::Idle(None));
            let (mark, mark_color, status) = match &state {
                RowState::Idle(None) => ("○", muted, "Not tested".to_owned()),
                RowState::Waiting => ("○", muted, "Waiting".to_owned()),
                RowState::Running(_) => ("◐", c.primary, "Running…".to_owned()),
                RowState::Idle(Some(result)) | RowState::Done(result) => {
                    let earlier = if result.cached { ", earlier run" } else { "" };
                    match result.outcome {
                        TestOutcome::Passed => (
                            "✓",
                            c.success,
                            format!("Passed in {}{earlier}", duration(result.duration)),
                        ),
                        TestOutcome::Failed(Some(code)) => {
                            ("✕", c.destructive, format!("Failed, exit {code}{earlier}"))
                        }
                        TestOutcome::Failed(None) => {
                            ("✕", c.destructive, format!("Stopped by a signal{earlier}"))
                        }
                        TestOutcome::Skipped => ("–", muted, format!("Skipped{earlier}")),
                        TestOutcome::NotCheckedOut => {
                            ("✕", c.destructive, "Couldn't check out".to_owned())
                        }
                    }
                }
            };
            let selected = self.selected == Some(index);
            div()
                .id(("test-commits.row", index))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(6.))
                .py(px(4.))
                .rounded(px(4.))
                .cursor_pointer()
                .when(selected, |row| row.bg(c.accent))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(index);
                    this.pinned = true;
                    cx.notify();
                }))
                .child(div().w(px(14.)).text_color(mark_color).child(mark))
                .child(
                    div()
                        .text_xs()
                        .font_family(theme.fonts.mono.clone())
                        .text_color(muted)
                        .child(commit.oid.as_str()[..7].to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .truncate()
                        .child(commit.summary.clone()),
                )
                .child(div().text_xs().text_color(muted).child(status))
        });
        let output = self.selected.and_then(|index| match self.rows.get(index)? {
            RowState::Running(text) => Some(last_lines(text)),
            RowState::Done(result) | RowState::Idle(Some(result)) => {
                Some(last_lines(&result.output))
            }
            _ => None,
        });
        let has_results = self
            .rows
            .iter()
            .any(|row| matches!(row, RowState::Done(_) | RowState::Idle(Some(_))));
        let option = |checkbox: Checkbox, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .child(checkbox.disabled(running).aria_label(label))
                .child(label)
        };
        let stop_option = option(
            Checkbox::new("test-commits.stop")
                .checked(self.stop_at_failure)
                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                    this.stop_at_failure = *checked;
                    cx.notify();
                })),
            "Stop at the first failure",
        );
        let merged_option = option(
            Checkbox::new("test-commits.merged")
                .checked(self.merged_in)
                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                    this.merged_in = *checked;
                    this.load(cx);
                })),
            "Include merged-in commits",
        );
        let clean_option = option(
            Checkbox::new("test-commits.clean")
                .checked(self.clean_build)
                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                    this.clean_build = *checked;
                    cx.notify();
                })),
            "Clean build output first",
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(12.))
            .child(dialog_title("test-commits.title", cx).child("Test Every Commit"))
            .child(dialog_description("test-commits.description", cx).child(
                "Runs a command on each commit of this branch, in a separate copy of the repository, so you know every commit builds before you push. A command that exits 0 passes, 125 skips the commit, and anything else fails.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_sm()
                    .child(div().w(px(72.)).child("Since"))
                    .child(div().flex_1().child(Input::new(&self.base).disabled(running).aria_label("Test commits since"))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_sm()
                    .child(div().w(px(72.)).child("Command"))
                    .child(div().flex_1().child(Input::new(&self.command).disabled(running).aria_label("Command to run"))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .child(stop_option)
                    .child(merged_option)
                    .child(clean_option),
            )
            .child(div().text_sm().child(summary))
            .child(
                div()
                    .id("test-commits.list")
                    .flex()
                    .flex_col()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when_some(output, |column, text| {
                column.child(
                    div()
                        .id("test-commits.output")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(c.muted)
                        .text_xs()
                        .font_family(theme.fonts.mono.clone())
                        .child(if text.trim().is_empty() {
                            "No output.".to_owned()
                        } else {
                            text
                        }),
                )
            })
            .when_some(self.error.clone(), |column, error| {
                column.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("test-commits.remove")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label("Remove Test Copy and Results")
                            .disabled(running || !(self.has_worktree || has_results))
                            .on_click(cx.listener(|this, _, _, cx| this.remove_worktree(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("test-commits.close")
                            .variant(ButtonVariant::Outline)
                            .label("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(TestCommitsEvent::Done))),
                    )
                    .when(has_results && !running, |footer| {
                        footer.child(
                            Button::new("test-commits.again")
                                .variant(ButtonVariant::Outline)
                                .label("Test Again")
                                .disabled(!command_typed)
                                .on_click(cx.listener(|this, _, _, cx| this.run(true, cx))),
                        )
                    })
                    .child(if running {
                        Button::new("test-commits.stop-run")
                            .label("Stop")
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    } else {
                        Button::new("test-commits.run")
                            .label(if commits.len() == 1 {
                                "Test 1 Commit".to_owned()
                            } else {
                                format!("Test {} Commits", commits.len())
                            })
                            .disabled(!command_typed || commits.is_empty() || self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.run(false, cx)))
                    }),
            )
    }
}
