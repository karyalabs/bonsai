//! Move Files into Git LFS: pick kinds of file already in history, such as
//! `*.psd`, then rewrite every branch, tag and remote branch so they're
//! stored with Git LFS, after a safety backup. Then force push, or restore
//! the backup.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use bonsai_git::{
    CancelToken, LfsHistoryScan, LfsMigrateReport, LfsMigrateStep, Repository, is_extension_pattern,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    confirm::Confirm,
    files::byte_size,
    purge_sheet::{callout, noun, pill, refs_noun, rewritten_by_remote, short_ref, stat},
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

const TITLE: &str = "Move Files into Git LFS";

/// Why a move failed, and its backup if it wrote one.
type MoveError = (String, Option<PathBuf>);

const MOVE: &str = "Move files into Git LFS";
const RESTORE: &str = "Restore from backup";

/// A finished force push: the remote and Git's error, if any.
type PushOutcome = (String, Result<(), String>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LfsEvent {
    Dismissed,
}

#[derive(Clone, Debug)]
pub enum Phase {
    Scanning,
    Pick(LfsHistoryScan),
    /// The picked kinds, with the scan to go back to.
    Review(LfsHistoryScan),
    Running,
    Restoring,
    Done(LfsMigrateReport),
    /// Git's error, and the backup when the move wrote one first.
    Failed(SharedString, Option<PathBuf>),
    Restored(usize),
    /// Asks before restoring `bundle`; Cancel goes back to `back`.
    ConfirmRestore {
        bundle: PathBuf,
        back: Box<Phase>,
    },
}

/// Cancels the history read when the sheet goes.
struct StopOnDrop(CancelToken);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub struct LfsSheet {
    model: Entity<RepositoryModel>,
    backup_dir: PathBuf,
    phase: Phase,
    selected: BTreeSet<String>,
    /// Patterns typed in, which the suggestions leave out.
    added: Vec<String>,
    pattern: Entity<InputState>,
    /// The repository's name, typed to confirm the rewrite.
    confirm: Entity<InputState>,
    outcome: Arc<Mutex<Option<Result<LfsMigrateReport, MoveError>>>>,
    step: Arc<Mutex<Option<LfsMigrateStep>>>,
    restored: Arc<Mutex<Option<Result<usize, String>>>>,
    pushed: Arc<Mutex<Vec<PushOutcome>>>,
    /// Push results per remote: `None` while pushing.
    pushes: BTreeMap<String, Option<Result<(), SharedString>>>,
    reading: Option<StopOnDrop>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LfsEvent> for LfsSheet {}

impl LfsSheet {
    pub fn new(
        model: Entity<RepositoryModel>,
        backup_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pattern = cx.new(|cx| InputState::new(window, cx).placeholder("*.psd"));
        let confirm = cx.new(|cx| InputState::new(window, cx).placeholder("Repository name"));
        let subscriptions = vec![
            cx.subscribe_in(&pattern, window, |this, _, event, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.add_pattern(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&confirm, window, |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.migrate(cx),
                _ => {}
            }),
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if let RepositoryEvent::OperationFinished { name, error, .. } = event {
                    this.pick_up_outcome(cx);
                    // Ours failed before it could say so, such as when it
                    // couldn't start.
                    let ours = match this.phase {
                        Phase::Running => name.as_ref() == MOVE,
                        Phase::Restoring => name.as_ref() == RESTORE,
                        _ => false,
                    };
                    if ours && let Some(error) = error {
                        this.phase = Phase::Failed(error.clone(), None);
                        cx.notify();
                    }
                }
            }),
        ];
        let mut this = Self {
            model,
            backup_dir,
            phase: Phase::Scanning,
            selected: BTreeSet::new(),
            added: Vec::new(),
            pattern,
            confirm,
            outcome: Arc::new(Mutex::new(None)),
            step: Arc::new(Mutex::new(None)),
            restored: Arc::new(Mutex::new(None)),
            pushed: Arc::new(Mutex::new(Vec::new())),
            pushes: BTreeMap::new(),
            reading: None,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.scan(cx);
        this
    }

    fn repository(&self, cx: &gpui_kit::App) -> Repository {
        self.model.read(cx).repository().clone()
    }

    fn repository_name(&self, cx: &gpui_kit::App) -> String {
        self.repository(cx)
            .root()
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned())
    }

    fn confirmed(&self, cx: &gpui_kit::App) -> bool {
        self.confirm.read(cx).value().trim() == self.repository_name(cx)
    }

    /// Reads which kinds of file take the most room in history.
    pub fn scan(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Scanning;
        let cancel = CancelToken::new();
        self.reading = Some(StopOnDrop(cancel.clone()));
        let repository = self.repository(cx);
        let read = cx.background_spawn(async move { repository.lfs_history_scan(Some(&cancel)) });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                this.phase = match result {
                    Ok(scan) => {
                        // Kinds .gitattributes already stores with LFS only
                        // need their earlier versions moved.
                        this.selected = scan
                            .candidates
                            .iter()
                            .filter(|c| c.tracked)
                            .map(|c| c.pattern.clone())
                            .collect();
                        Phase::Pick(scan)
                    }
                    Err(error) => Phase::Failed(
                        format!("Bonsai couldn't read history: {error}").into(),
                        None,
                    ),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    #[must_use]
    pub fn selected(&self) -> &BTreeSet<String> {
        &self.selected
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Restoring)
    }

    pub fn toggle(&mut self, pattern: &str, cx: &mut Context<Self>) {
        if !self.selected.remove(pattern) {
            self.selected.insert(pattern.to_owned());
        }
        cx.notify();
    }

    /// The typed pattern, as `*.ext`: a bare `psd` or `.psd` counts.
    fn typed_pattern(&self, cx: &gpui_kit::App) -> Option<String> {
        let typed = self.pattern.read(cx).value().trim().to_owned();
        let pattern = if typed.starts_with("*.") {
            typed
        } else {
            format!("*.{}", typed.trim_start_matches('.'))
        };
        is_extension_pattern(&pattern).then_some(pattern)
    }

    pub fn add_pattern(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pattern) = self.typed_pattern(cx) else {
            return;
        };
        let suggested = match &self.phase {
            Phase::Pick(scan) => scan.candidates.iter().any(|c| c.pattern == pattern),
            _ => return,
        };
        if !suggested && !self.added.contains(&pattern) {
            self.added.push(pattern.clone());
        }
        self.selected.insert(pattern);
        self.pattern
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Shows what the move changes, asking for the repository's name.
    pub fn review(&mut self, cx: &mut Context<Self>) {
        let Phase::Pick(scan) = &self.phase else {
            return;
        };
        if self.selected.is_empty()
            || !scan.blockers.is_empty()
            || !scan.lfs_installed
            || scan.detached
        {
            return;
        }
        self.phase = Phase::Review(scan.clone());
        cx.notify();
    }

    pub fn migrate(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Review(_)) || !self.confirmed(cx) {
            return;
        }
        self.phase = Phase::Running;
        let patterns: Vec<String> = self.selected.iter().cloned().collect();
        let backup_dir = self.backup_dir.clone();
        let outcome = self.outcome.clone();
        let step = self.step.clone();
        self.model.update(cx, |model, cx| {
            model.run_with(
                MOVE,
                UndoHints {
                    irreversible: true,
                    ..UndoHints::default()
                },
                move |repository| {
                    let report = repository
                        .lfs_migrate_history(&patterns, &backup_dir, &|s| {
                            if let Ok(mut slot) = step.lock() {
                                *slot = Some(s);
                            }
                        })
                        .map_err(|error| {
                            let backup = match &error {
                                bonsai_git::Error::Purge { backup, .. } => backup.clone(),
                                _ => None,
                            };
                            (error.to_string(), backup)
                        });
                    if let Ok(mut slot) = outcome.lock() {
                        *slot = Some(report);
                    }
                    // The sheet shows the outcome, success or not.
                    Ok(())
                },
                cx,
            );
        });
        // Redraw the step while the move runs.
        self.tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        matches!(this.phase, Phase::Running)
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn pick_up_outcome(&mut self, cx: &mut Context<Self>) {
        if let Some(outcome) = self.outcome.lock().ok().and_then(|mut slot| slot.take()) {
            self.phase = match outcome {
                Ok(report) => Phase::Done(report),
                Err((error, backup)) => Phase::Failed(error.into(), backup),
            };
        }
        if let Some(restored) = self.restored.lock().ok().and_then(|mut slot| slot.take()) {
            self.phase = match restored {
                Ok(count) => Phase::Restored(count),
                Err(error) => Phase::Failed(error.into(), None),
            };
        }
        let pushed = self
            .pushed
            .lock()
            .map_or_default(|mut list| std::mem::take(&mut *list));
        for (remote, result) in pushed {
            self.pushes.insert(remote, Some(result.map_err(Into::into)));
        }
        cx.notify();
    }

    fn remote_names(&self, cx: &gpui_kit::App) -> Vec<String> {
        self.model
            .read(cx)
            .snapshot()
            .map_or_default(|s| s.remotes.iter().map(|r| r.name.clone()).collect())
    }

    /// Force pushes one remote's rewritten branches, each with a lease on
    /// its commit before the rewrite. Git LFS's pre-push hook uploads the
    /// files.
    pub fn push_remote(&mut self, remote: String, cx: &mut Context<Self>) {
        let Phase::Done(report) = &self.phase else {
            return;
        };
        let remotes = self.remote_names(cx);
        let Some(branches) = rewritten_by_remote(&report.remote_updates, &remotes).remove(&remote)
        else {
            return;
        };
        self.pushes.insert(remote.clone(), None);
        let name = format!("Force push rewritten branches to {remote}");
        let results = self.pushed.clone();
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    let outcome = repository
                        .push_rewritten(&remote, &branches, Some(progress), Some(cancel))
                        .and_then(|()| repository.drop_lfs_push_refs(Some(&remote)))
                        .map_err(|e| e.to_string());
                    if let Ok(mut results) = results.lock() {
                        results.push((remote, outcome));
                    }
                    Ok(())
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Asks before restoring `bundle`, coming back to the current step on
    /// Cancel.
    pub fn ask_restore(&mut self, bundle: PathBuf, cx: &mut Context<Self>) {
        let back = Box::new(self.phase.clone());
        self.phase = Phase::ConfirmRestore { bundle, back };
        cx.notify();
    }

    /// Restores a backup bundle: the one this move wrote, or one the user
    /// picks.
    pub fn restore(&mut self, bundle: PathBuf, cx: &mut Context<Self>) {
        let slot = self.restored.clone();
        self.phase = Phase::Restoring;
        self.model.update(cx, |model, cx| {
            model.run(
                RESTORE,
                move |repository| {
                    let restored = repository
                        .restore_lfs_backup(&bundle)
                        .map(|changes| changes.len())
                        .map_err(|e| e.to_string());
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(restored);
                    }
                    Ok(())
                },
                cx,
            );
        });
        cx.notify();
    }

    fn choose_backup(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Restore".into()),
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = prompt.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.ask_restore(path, cx));
            }
        }));
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(LfsEvent::Dismissed);
    }

    /// The picked kinds' versions and size in history, from the scan;
    /// typed-in kinds count as nothing until the move reads them.
    fn picked_totals(&self, scan: &LfsHistoryScan) -> (usize, u64) {
        scan.candidates
            .iter()
            .filter(|c| self.selected.contains(&c.pattern))
            .fold((0, 0), |(versions, bytes), c| {
                (versions + c.versions, bytes + c.bytes)
            })
    }

    fn render_row(
        &self,
        index: usize,
        pattern: &str,
        detail: String,
        tracked: bool,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let checked = self.selected.contains(pattern);
        let toggle = |pattern: String| {
            cx.listener(move |this: &mut Self, _, _, cx| this.toggle(&pattern, cx))
        };
        div()
            .id(("lfs.row", index))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(6.))
            .py(px(5.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|this| this.bg(c.muted))
            .on_click(toggle(pattern.to_owned()))
            .child(
                div()
                    .id(("lfs.check-wrap", index))
                    .flex_none()
                    // The row toggles too; stop the click there so it counts once.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Checkbox::new(("lfs.check", index))
                            .checked(checked)
                            .aria_label(pattern.to_owned())
                            .on_change({
                                let pattern = pattern.to_owned();
                                cx.listener(move |this, _, _, cx| this.toggle(&pattern, cx))
                            }),
                    ),
            )
            .child(pill(pattern.to_owned(), theme).flex_none())
            .when(tracked, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .px(px(6.))
                        .rounded(px(4.))
                        .bg(c.muted)
                        .text_color(c.muted_foreground)
                        .child("New commits use LFS"),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(detail),
            )
            .into_any_element()
    }

    fn render_list(
        &self,
        scan: &LfsHistoryScan,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        if scan.candidates.is_empty() && self.added.is_empty() {
            return div()
                .p(px(8.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("No kind of file takes 1 MB or more in history. Type one below to move it anyway.")
                .into_any_element();
        }
        let mut rows = div()
            .id("lfs.list")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(4.));
        for (i, candidate) in scan.candidates.iter().enumerate() {
            let detail = format!(
                "{} {} · {} · largest {}",
                candidate.versions,
                noun(candidate.versions, "version", "versions"),
                byte_size(candidate.bytes),
                byte_size(candidate.largest)
            );
            rows = rows.child(self.render_row(
                i,
                &candidate.pattern,
                detail,
                candidate.tracked,
                theme,
                cx,
            ));
        }
        let offset = scan.candidates.len();
        for (i, pattern) in self.added.iter().enumerate() {
            rows = rows.child(self.render_row(
                offset + i,
                pattern,
                "Added by you".to_owned(),
                false,
                theme,
                cx,
            ));
        }
        rows.into_any_element()
    }

    fn render_pick(&self, scan: &LfsHistoryScan, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let ready = scan.blockers.is_empty()
            && scan.lfs_installed
            && !scan.detached
            && !self.selected.is_empty();
        let (versions, bytes) = self.picked_totals(scan);
        let can_add = self.typed_pattern(cx).is_some();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("lfs.title", cx).child(TITLE))
            .child(dialog_description("lfs.description", cx).child(
                "Big files in history make every clone download every version. Pick the kinds of file to store with Git LFS instead: each commit keeps a small pointer, and clones fetch only the versions they check out.",
            ))
            .when(!scan.lfs_installed, |this| {
                this.child(callout(
                    LucideIcon::TriangleExclamationPoint,
                    c.warning,
                    &[
                        "Git LFS isn't installed. Install it (brew install git-lfs), then open this again.",
                    ],
                    &theme,
                ))
            })
            .child(
                div()
                    .h(px(220.))
                    .border_1()
                    .border_color(c.border)
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(self.render_list(scan, &theme, cx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.pattern).aria_label("Kind of file")),
                    )
                    .child(
                        Button::new("lfs.add")
                            .variant(ButtonVariant::Outline)
                            .label("Add")
                            .disabled(!can_add)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_pattern(window, cx);
                            })),
                    ),
            )
            .when(!self.selected.is_empty() && versions > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(format!(
                            "{versions} file {} in history, {} in all.",
                            noun(versions, "version", "versions"),
                            byte_size(bytes)
                        )),
                )
            })
            .children(
                scan.blockers
                    .iter()
                    .map(bonsai_git::PurgeBlocker::lfs_message)
                    .chain(scan.detached.then(|| {
                        bonsai_git::LFS_DETACHED.to_owned()
                    }))
                    .map(|message| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_sm()
                    .text_color(c.destructive)
                    .child(
                        lucide(LucideIcon::CircleExclamationPoint)
                            .size(px(14.))
                            .flex_none()
                            .text_color(c.destructive),
                    )
                    .child(message)
            }))
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("lfs.restore")
                            .variant(ButtonVariant::Ghost)
                            .label("Restore a Backup…")
                            .on_click(cx.listener(|this, _, _, cx| this.choose_backup(cx))),
                    )
                    .child(
                        Button::new("lfs.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        Button::new("lfs.next")
                            .label("Review…")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.review(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_review(&self, scan: &LfsHistoryScan, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let name = self.repository_name(cx);
        let (versions, bytes) = self.picked_totals(scan);
        let mut warnings = vec![
            "Every branch and tag is rewritten, remote branches once you force push them, so commit hashes change and signatures on rewritten commits and tags are dropped. Stashes keep the old history.",
            "Bonsai saves a backup of every branch and tag first, adds the kinds to .gitattributes in every commit, and never pushes on its own.",
        ];
        let remotes = !self.remote_names(cx).is_empty();
        if remotes {
            warnings.push(
                "Branches already on a remote need a force push afterwards, and anyone who cloned should clone again. The remote must accept Git LFS uploads.",
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("lfs.title", cx).child(TITLE))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(self.selected.iter().map(|p| pill(p.clone(), &theme))),
            )
            .when(versions > 0, |this| {
                this.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(stat(
                            versions,
                            noun(versions, "file version to move", "file versions to move"),
                            &theme,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .p(px(10.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(c.border)
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .child(byte_size(bytes)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child("to move to Git LFS"),
                                ),
                        ),
                )
            })
            .child(callout(
                LucideIcon::TriangleExclamationPoint,
                c.warning,
                &warnings,
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .text_sm()
                    .child(format!("Type {name} to confirm."))
                    .child(Input::new(&self.confirm).aria_label("Repository name")),
            )
            .child(
                Confirm::new(
                    "lfs",
                    "Back Up and Move",
                    {
                        let scan = scan.clone();
                        move |this: &mut Self, _, cx| {
                            this.phase = Phase::Pick(scan.clone());
                            cx.notify();
                        }
                    },
                    |this, _, cx| this.migrate(cx),
                )
                .cancel_label("Back")
                .enabled(self.confirmed(cx))
                .footer(cx),
            )
            .into_any_element()
    }

    fn render_running(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let step = self.step.lock().ok().and_then(|s| *s);
        let order = [
            (
                LfsMigrateStep::Backup,
                "Save a backup of every branch, tag and lost commit",
            ),
            (LfsMigrateStep::Rewrite, "Rewrite history with Git LFS"),
            (
                LfsMigrateStep::Verify,
                "Check that no copy is left in history",
            ),
        ];
        let current = step.and_then(|step| order.iter().position(|(s, _)| *s == step));
        let mut list = div().flex().flex_col().gap(px(8.));
        for (i, (_, label)) in order.iter().enumerate() {
            let (icon, color) = match current {
                Some(at) if i < at => (LucideIcon::CircleCheck, c.success),
                Some(at) if i == at => (LucideIcon::LoaderCircle, c.foreground),
                _ => (LucideIcon::Circle, c.muted_foreground),
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_sm()
                    .text_color(if current.is_some_and(|at| i <= at) {
                        c.foreground
                    } else {
                        c.muted_foreground
                    })
                    .child(lucide(icon).size(px(14.)).text_color(color))
                    .child(*label),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("lfs.title", cx).child(TITLE))
            .child(
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(if step.is_none() {
                        "Waiting for other operations to finish…"
                    } else {
                        "Keep Bonsai open until this finishes."
                    }),
            )
            .child(list)
            .into_any_element()
    }

    fn render_done(
        &self,
        report: &LfsMigrateReport,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let remotes = self.remote_names(cx);
        let by_remote = rewritten_by_remote(&report.remote_updates, &remotes);
        let backup = report.backup.clone();
        let names: Vec<String> = report.refs.iter().map(|r| r.name.clone()).collect();
        let tags = names.iter().any(|n| n.starts_with("refs/tags/"));
        let mut pushes = div().flex().flex_col().gap(px(6.));
        for (remote, branches) in &by_remote {
            let list = branches
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let target = remote.clone();
            pushes = pushes.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .text_sm()
                    .child(div().min_w_0().child(format!("{remote}: {list}")))
                    .child(match self.pushes.get(remote) {
                        None => Button::new(SharedString::from(format!("lfs.push.{remote}")))
                            .variant(ButtonVariant::Destructive)
                            .label("Force Push with Lease")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.push_remote(target.clone(), cx);
                            }))
                            .into_any_element(),
                        Some(None) => div().text_xs().child("Pushing…").into_any_element(),
                        Some(Some(Ok(()))) => div().text_xs().child("Pushed").into_any_element(),
                        Some(Some(Err(error))) => div()
                            .text_xs()
                            .text_color(c.destructive)
                            .child(error.clone())
                            .into_any_element(),
                    }),
            );
        }
        let mut advice = vec![
            "The old copies stay in this repository until Optimize Repository prunes them, so the backup can still restore them.",
        ];
        if tags {
            advice.push(
                "Rewritten tags aren't pushed. If the remote has them, push each one again with force from Terminal.",
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(lucide(LucideIcon::CircleCheck).size(px(18.)).text_color(c.success))
                    .child(dialog_title("lfs.title", cx).child("Moved into Git LFS")),
            )
            .child(div().text_sm().child(format!(
                "{} file {} ({}) of {} are now stored with Git LFS.",
                report.versions,
                noun(report.versions, "version", "versions"),
                byte_size(report.bytes),
                report.patterns.join(", ")
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(format!("{}:", capitalized(refs_noun(&names)))),
                    )
                    .children(names.iter().take(12).map(|n| pill(short_ref(n), &theme))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!("Backup: {}", backup.display())),
            )
            .when(!by_remote.is_empty(), |this| {
                this.child(div().text_sm().child(
                    "These remote branches still have the files in history. Force push to replace them and upload the LFS files; the push stops if someone has pushed since your last fetch.",
                ))
                .child(pushes)
            })
            .child(callout(LucideIcon::Info, c.muted_foreground, &advice, &theme))
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("lfs.reveal")
                            .variant(ButtonVariant::Ghost)
                            .label("Show Backup")
                            .on_click({
                                let backup = backup.clone();
                                move |_, _, cx| cx.reveal_path(&backup)
                            }),
                    )
                    .child(
                        Button::new("lfs.undo")
                            .variant(ButtonVariant::Outline)
                            .label("Restore Original History")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ask_restore(backup.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new("lfs.done")
                            .label("Done")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_confirm_restore(
        &self,
        bundle: &std::path::Path,
        back: Phase,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let file = bundle
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let restore = bundle.to_path_buf();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("lfs.title", cx).child("Restore from Backup?"))
            .child(dialog_description("lfs.restore-description", cx).child(format!(
                "Every branch and tag in {file} goes back to where the backup has it, and .gitattributes loses the lines the move added. Commits made on them since the backup are no longer on those branches, though Recover Lost Commits can still find them. A remote you already force pushed to keeps the moved history until you push to it again."
            )))
            .child(
                Confirm::new(
                    "lfs.restore",
                    "Restore",
                    move |this: &mut Self, _, cx| {
                        this.phase = back.clone();
                        cx.notify();
                    },
                    move |this, _, cx| this.restore(restore.clone(), cx),
                )
                .footer(cx),
            )
            .into_any_element()
    }
}

impl LfsSheet {
    /// A failure after the backup: history may be part rewritten, so
    /// offer the backup.
    fn render_failed(
        &self,
        error: &SharedString,
        backup: PathBuf,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("lfs.title", cx).child("Moving into Git LFS Failed"))
            .child(div().text_sm().child(error.clone()))
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("lfs.failed-restore")
                            .variant(ButtonVariant::Outline)
                            .label("Restore Original History")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ask_restore(backup.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new("lfs.close")
                            .label("Close")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            )
            .into_any_element()
    }
}

/// "branches rewritten" as "Branches rewritten".
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

impl Render for LfsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let status = |text: &str, cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(dialog_title("lfs.title", cx).child(TITLE))
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(text.to_owned()),
                )
                .into_any_element()
        };
        let closing = |title: &str, text: SharedString, cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(dialog_title("lfs.title", cx).child(title.to_owned()))
                .child(div().text_sm().child(text))
                .child(
                    dialog_footer(cx).child(
                        Button::new("lfs.close")
                            .label("Close")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
                )
                .into_any_element()
        };
        let body = match self.phase.clone() {
            Phase::Scanning => status("Measuring the files in history…", cx),
            Phase::Pick(scan) => self.render_pick(&scan, cx),
            Phase::Review(scan) => self.render_review(&scan, cx),
            Phase::Running => self.render_running(&theme, cx),
            Phase::Restoring => status("Restoring the backup…", cx),
            Phase::Done(report) => self.render_done(&report, cx),
            Phase::Failed(error, None) => closing("Moving into Git LFS Failed", error, cx),
            Phase::Failed(error, Some(backup)) => self.render_failed(&error, backup, cx),
            Phase::ConfirmRestore { bundle, back } => {
                self.render_confirm_restore(&bundle, *back, cx)
            }
            Phase::Restored(count) => closing(
                "History Restored",
                format!(
                    "{count} {} back where {} before the move.",
                    noun(count, "branch or tag is", "branches and tags are"),
                    noun(count, "it was", "they were")
                )
                .into(),
                cx,
            ),
        };
        div().w_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bonsai_git::Git;
    use gpui_kit::TestAppContext;

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(dir))
            .unwrap()
            .stdout_lossy()
    }

    #[test]
    fn capitalizes_labels() {
        assert_eq!(capitalized("branches rewritten"), "Branches rewritten");
        assert_eq!(capitalized(""), "");
    }

    #[gpui_kit::test]
    fn moves_the_picked_kind_into_lfs_and_restores(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("art-repo");
        std::fs::create_dir(&root).unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
        if repository.lfs_version().is_none() {
            eprintln!("skipping: git-lfs isn't installed");
            return;
        }
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        let blob: Vec<u8> = (0..1_200_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        std::fs::write(root.join("cover.psd"), &blob).unwrap();
        std::fs::write(root.join("notes.txt"), "notes").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "art"]);
        let before = git(&root, &["rev-parse", "HEAD"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let backups = dir.path().join("backups");
        let (sheet, cx) =
            cx.add_window_view(|window, cx| LfsSheet::new(model.clone(), backups, window, cx));
        cx.run_until_parked();
        let Phase::Pick(scan) = sheet.read_with(cx, |sheet, _| sheet.phase().clone()) else {
            panic!("expected the picker");
        };
        assert_eq!(
            scan.candidates
                .iter()
                .map(|c| c.pattern.as_str())
                .collect::<Vec<_>>(),
            ["*.psd"]
        );
        assert!(sheet.read_with(cx, |sheet, _| sheet.selected().is_empty()));
        sheet.update(cx, |sheet, cx| {
            sheet.toggle("*.psd", cx);
            sheet.review(cx);
        });
        assert!(matches!(
            sheet.read_with(cx, |sheet, _| sheet.phase().clone()),
            Phase::Review(_)
        ));
        // Not confirmed yet.
        sheet.update(cx, LfsSheet::migrate);
        assert!(matches!(
            sheet.read_with(cx, |sheet, _| sheet.phase().clone()),
            Phase::Review(_)
        ));
        let confirm = sheet.read_with(cx, |sheet, _| sheet.confirm.clone());
        confirm.update_in(cx, |input, window, cx| {
            input.set_value("art-repo", window, cx);
        });
        sheet.update(cx, LfsSheet::migrate);
        cx.run_until_parked();
        let Phase::Done(report) = sheet.read_with(cx, |sheet, _| sheet.phase().clone()) else {
            panic!(
                "expected the move to finish: {:?}",
                sheet.read_with(cx, |sheet, _| sheet.phase().clone())
            );
        };
        assert_eq!(report.versions, 1);
        assert!(git(&root, &["show", "HEAD:cover.psd"]).starts_with("version https://git-lfs"));
        assert_eq!(std::fs::read(root.join("cover.psd")).unwrap(), blob);

        sheet.update(cx, |sheet, cx| sheet.restore(report.backup.clone(), cx));
        cx.run_until_parked();
        assert!(matches!(
            sheet.read_with(cx, |sheet, _| sheet.phase().clone()),
            Phase::Restored(_)
        ));
        assert_eq!(git(&root, &["rev-parse", "HEAD"]), before);
        assert_eq!(git(&root, &["status", "--porcelain"]), "");
    }
}
