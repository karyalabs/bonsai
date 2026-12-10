//! The bar shown while bisecting: what is being tested, how many steps are
//! left, Good, Bad and Skip, a command to run at each step, and the first
//! bad commit once found (CONTEXT.md: Bisect).

use bonsai_git::{BisectGoal, BisectState, BisectVerdict, InProgress, Oid};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
        tooltip::text_tooltip,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BisectEvent {
    /// Show this commit in History.
    ShowCommit(Oid),
    /// Open the repository at this path once the named operation succeeds.
    OpenAfter(SharedString, std::path::PathBuf),
    /// The bisect in this worktree, which Bonsai made for it, is done:
    /// close its tab and remove it through the worktree it came from.
    RemoveWorktree {
        home: std::path::PathBuf,
        path: std::path::PathBuf,
    },
}

pub struct BisectBar {
    model: Entity<RepositoryModel>,
    state: Option<BisectState>,
    /// For a worktree Bonsai made to bisect in, the one it came from.
    home: Option<std::path::PathBuf>,
    /// Whether removing that worktree is under way.
    removing: bool,
    /// The command field, once Run Command is chosen.
    command: Option<Entity<InputState>>,
    load: Option<Task<()>>,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<BisectEvent> for BisectBar {}

fn short(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

/// What Good and Bad are called while looking for `goal`.
fn labels(goal: BisectGoal) -> (&'static str, &'static str) {
    match goal {
        BisectGoal::Bug => ("Good", "Bad"),
        BisectGoal::Fix => ("Broken", "Fixed"),
    }
}

impl BisectBar {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            // Finding the culprit leaves HEAD where it is, so the snapshot
            // may not change: reload after every operation too.
            if matches!(
                event,
                RepositoryEvent::SnapshotChanged | RepositoryEvent::OperationFinished { .. }
            ) {
                this.reload(cx);
            }
        });
        let mut this = Self {
            model,
            state: None,
            home: None,
            removing: false,
            command: None,
            load: None,
            subscriptions: vec![subscription],
        };
        this.reload(cx);
        this
    }

    #[must_use]
    pub fn state(&self) -> Option<&BisectState> {
        self.state.as_ref()
    }

    /// Reads the bisect state when the snapshot says one is in progress.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let bisecting = self
            .model
            .read(cx)
            .snapshot()
            .is_some_and(|s| s.operation == Some(InProgress::Bisect));
        if !bisecting {
            if self.state.take().is_some() {
                self.command = None;
                cx.notify();
            }
            return;
        }
        let repository = self.model.read(cx).repository().clone();
        let read = cx.background_spawn(async move {
            (repository.bisect_state(), repository.bisect_worktree_home())
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let (state, home) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.state = state.ok().flatten();
                this.home = home;
                cx.notify();
            });
        }));
    }

    /// Marks the commit being tested.
    pub fn mark(&mut self, verdict: BisectVerdict, cx: &mut Context<Self>) {
        let (good, bad) = labels(self.state.as_ref().map_or_default(|s| s.goal));
        let name = match verdict {
            BisectVerdict::Good => format!("Bisect: Mark {good}"),
            BisectVerdict::Bad => format!("Bisect: Mark {bad}"),
            BisectVerdict::Skip => "Bisect: Skip".to_owned(),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.bisect_mark(verdict).map(drop),
                cx,
            );
        });
    }

    /// Takes back the last mark, to answer it again.
    pub fn undo_mark(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run(
                "Bisect: Undo Mark",
                |repository| repository.bisect_undo_mark().map(drop),
                cx,
            );
        });
    }

    /// Marks a commit picked in History, starting a bisect if needed.
    pub fn mark_commit(
        &mut self,
        oid: Oid,
        verdict: BisectVerdict,
        goal: BisectGoal,
        scope: bonsai_git::BisectScope,
        cx: &mut Context<Self>,
    ) {
        let (good, bad) = labels(goal);
        let name = format!(
            "Bisect: Mark {} {}",
            short(&oid),
            if verdict == BisectVerdict::Good {
                good
            } else {
                bad
            }
        );
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    repository
                        .bisect_mark_commit_in(oid.as_str(), verdict, goal, &scope)
                        .map(drop)
                },
                cx,
            );
        });
    }

    /// Ends the bisect and goes back to where it started; in a worktree
    /// Bonsai made for it, removes that worktree instead.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.command = None;
        if let Some(home) = self.home.clone() {
            if self.removing {
                return;
            }
            self.removing = true;
            cx.notify();
            let path = self.model.read(cx).repository().root().to_path_buf();
            cx.emit(BisectEvent::RemoveWorktree { home, path });
            return;
        }
        self.model.update(cx, |model, cx| {
            model.run("Stop Bisect", bonsai_git::Repository::bisect_reset, cx);
        });
    }

    /// Shows the command field.
    pub fn ask_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command.is_some() {
            return;
        }
        let placeholder = match self.state.as_ref().map_or_default(|s| s.goal) {
            BisectGoal::Bug => "Command that fails on bad commits, e.g. cargo test parser",
            BisectGoal::Fix => "Command that passes once it's fixed, e.g. cargo test parser",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        input.update(cx, |input, cx| input.focus(window, cx));
        self.subscriptions.push(cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.run_command(cx);
                }
            },
        ));
        self.command = Some(input);
        cx.notify();
    }

    /// Runs the command at each step until the first bad commit is found.
    pub fn run_command(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.command else {
            return;
        };
        let command = input.read(cx).value().trim().to_owned();
        if command.is_empty() {
            return;
        }
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Bisect: Run {command}"),
                move |repository| repository.bisect_run(&command).map(drop),
                cx,
            );
        });
    }

    /// Moves the bisect to a new worktree next to this one, leaving this
    /// one's uncommitted changes alone, and opens it.
    pub fn move_to_worktree(&mut self, cx: &mut Context<Self>) {
        let path = self.model.read(cx).repository().bisect_worktree_path();
        let name: SharedString = format!(
            "Move Bisect to {}",
            path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned()
            )
        )
        .into();
        cx.emit(BisectEvent::OpenAfter(name.clone(), path.clone()));
        // Undo can't take a worktree back, and this one's HEAD only goes
        // back to where the bisect started.
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                name,
                move |repository| repository.move_bisect_to_worktree(&path),
                cx,
            );
        });
    }

    /// Whether tracked files have changes a bisect's checkouts could run
    /// into.
    fn has_changes(&self, cx: &gpui_kit::App) -> bool {
        self.model.read(cx).snapshot().is_some_and(|s| {
            s.changes
                .iter()
                .any(|change| change.kind != bonsai_git::ChangeKind::Untracked)
        })
    }

    fn busy(&self, cx: &gpui_kit::App) -> bool {
        self.removing || self.model.read(cx).running().is_some()
    }

    /// Removing this worktree failed: it can be tried again.
    pub fn removal_failed(&mut self, cx: &mut Context<Self>) {
        self.removing = false;
        cx.notify();
    }
}

impl Render for BisectBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(state) = self.state.clone() else {
            return div().into_any_element();
        };
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let busy = self.busy(cx);
        let fix = state.goal == BisectGoal::Fix;
        let (good_label, bad_label) = labels(state.goal);
        let mono = theme.fonts.mono.clone();
        let commit_label = |oid: &Oid, summary: &str| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono.clone())
                        .text_color(c.muted_foreground)
                        .child(short(oid)),
                )
                .child(div().min_w_0().truncate().child(summary.to_owned()))
        };
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .label(label)
                .disabled(busy)
        };

        let (icon, icon_color, headline, detail): (
            LucideIcon,
            _,
            SharedString,
            gpui_kit::AnyElement,
        ) = if let Some(found) = &state.found {
            (
                if fix {
                    LucideIcon::Wrench
                } else {
                    LucideIcon::Crosshair
                },
                if fix { c.primary } else { c.destructive },
                if fix {
                    "Found the commit that fixed it"
                } else {
                    "Found the first bad commit"
                }
                .into(),
                commit_label(&found.oid, &found.summary).into_any_element(),
            )
        } else if state.needs_more_marks() {
            let missing = match (fix, state.bad.is_none()) {
                (false, true) => "Mark a bad commit in History, or mark the commit you're on.",
                (false, false) => "Now mark a good commit in History: one from before the problem.",
                (true, true) => "Mark a fixed commit in History, or mark the commit you're on.",
                (true, false) => "Now mark a broken commit in History: one from before the fix.",
            };
            (
                LucideIcon::Search,
                c.foreground,
                "Bisecting".into(),
                div()
                    .text_color(c.muted_foreground)
                    .child(missing)
                    .into_any_element(),
            )
        } else {
            let steps = state.steps_left();
            let headline = format!(
                "Bisecting · about {steps} step{} left{}",
                if steps == 1 { "" } else { "s" },
                state.scope.describe().map_or_default(|note| {
                    let mut note = note;
                    if let Some(first) = note.get_mut(..1) {
                        first.make_ascii_lowercase();
                    }
                    format!(" · {note}")
                })
            );
            let detail = match &state.current {
                Some(current) => div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(c.muted_foreground)
                            .child("Testing"),
                    )
                    .child(commit_label(&current.oid, &current.summary))
                    .into_any_element(),
                None => div().into_any_element(),
            };
            (LucideIcon::Search, c.foreground, headline.into(), detail)
        };

        let undo = state.last_mark.as_ref().map(|mark| {
            let (old, new) = state.goal.terms();
            let (good, bad) = labels(state.goal);
            let marked = if mark.term == new {
                format!("marked {}", bad.to_lowercase())
            } else if mark.term == old {
                format!("marked {}", good.to_lowercase())
            } else {
                "skipped".to_owned()
            };
            let tip: SharedString = format!("Forget that {} was {marked}", short(&mark.oid)).into();
            div()
                .id("bisect.undo.tip")
                .child(
                    Button::new("bisect.undo")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Ghost)
                        .label("Undo Mark")
                        .aria_label(tip.clone())
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.undo_mark(cx))),
                )
                .tooltip(move |_, cx| text_tooltip(tip.clone(), cx))
        });
        let offer_move = self.home.is_none() && state.found.is_none() && self.has_changes(cx);
        let in_worktree = self.home.is_some();
        let mut actions = div().flex().items_center().gap(px(4.)).flex_shrink_0();
        if offer_move {
            let tip: SharedString =
                "You have uncommitted changes. The bisect moves to a new worktree next to this one and checks out commits there; untracked and ignored files, such as build output, and submodules don't come along."
                    .into();
            actions = actions.child(
                div()
                    .id("bisect.move.tip")
                    .child(
                        button("bisect.move", "Use Separate Worktree")
                            .on_click(cx.listener(|this, _, _, cx| this.move_to_worktree(cx))),
                    )
                    .tooltip(move |_, cx| text_tooltip(tip.clone(), cx)),
            );
        }
        if let Some(found) = &state.found {
            let oid = found.oid.clone();
            actions = actions
                .child(button("bisect.show", "Show Commit").on_click(
                    cx.listener(move |_, _, _, cx| cx.emit(BisectEvent::ShowCommit(oid.clone()))),
                ))
                .children(undo)
                .child(
                    Button::new("bisect.finish")
                        .size(ButtonSize::Sm)
                        .label(if in_worktree {
                            "Finish and Remove"
                        } else {
                            "Finish"
                        })
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                );
        } else {
            let can_test = state.current.is_some();
            actions = actions
                .child(
                    button("bisect.good", good_label)
                        .disabled(busy || !can_test)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mark(BisectVerdict::Good, cx);
                        })),
                )
                .child(
                    button("bisect.bad", bad_label)
                        .disabled(busy || !can_test)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mark(BisectVerdict::Bad, cx);
                        })),
                )
                .when(!state.needs_more_marks(), |this| {
                    this.child(
                        button("bisect.skip", "Skip").on_click(
                            cx.listener(|this, _, _, cx| this.mark(BisectVerdict::Skip, cx)),
                        ),
                    )
                    .child(button("bisect.run", "Run Command…").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.ask_command(window, cx);
                        },
                    )))
                })
                .children(undo)
                .child(
                    Button::new("bisect.stop")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Ghost)
                        .label(if in_worktree {
                            "Stop and Remove"
                        } else {
                            "Stop"
                        })
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                );
        }

        let command_row = self
            .command
            .clone()
            .filter(|_| state.found.is_none())
            .map(|input| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&input).aria_label("Bisect command")),
                    )
                    .child(
                        Button::new("bisect.run.go")
                            .size(ButtonSize::Sm)
                            .label("Run")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.run_command(cx))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .flex_shrink_0()
                            .child(if fix {
                                "Exit 0 is fixed, 125 skips, anything else is broken."
                            } else {
                                "Exit 0 is good, 125 skips, anything else is bad."
                            }),
                    )
            });

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .bg(c.muted)
            .border_b_1()
            .border_color(c.border)
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        lucide(icon)
                            .size(px(16.))
                            .flex_none()
                            .text_color(icon_color),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(headline),
                    )
                    .child(div().flex_1().min_w_0().child(detail))
                    .child(actions),
            )
            .children(command_row)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let g = Git::locate(None).unwrap();
        g.run(&g.command(args.iter().copied()).cwd(dir))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    }

    #[gpui_kit::test]
    fn bisects_from_history_marks_to_the_first_bad_commit(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        let mut commits = Vec::new();
        for i in 1..=8 {
            let value = if i >= 6 { "broken" } else { "fine" };
            std::fs::write(root.join("value.txt"), format!("{value} {i}")).unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-qm", &format!("Commit {i}")]);
            commits.push(Oid::new(git(root, &["rev-parse", "HEAD"])));
        }

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let bar = cx.new(|cx| BisectBar::new(model.clone(), cx));
        cx.run_until_parked();
        bar.read_with(cx, |bar, _| assert!(bar.state().is_none()));

        bar.update(cx, |bar, cx| {
            bar.mark_commit(
                commits[7].clone(),
                BisectVerdict::Bad,
                BisectGoal::Bug,
                bonsai_git::BisectScope::default(),
                cx,
            );
            bar.mark_commit(
                commits[0].clone(),
                BisectVerdict::Good,
                BisectGoal::Bug,
                bonsai_git::BisectScope::default(),
                cx,
            );
        });
        cx.run_until_parked();
        for _ in 0..4 {
            let done = bar.read_with(cx, |bar, _| {
                let state = bar.state().expect("bisecting");
                assert!(!state.needs_more_marks());
                state.found.is_some()
            });
            if done {
                break;
            }
            let broken = std::fs::read_to_string(root.join("value.txt"))
                .unwrap()
                .starts_with("broken");
            bar.update(cx, |bar, cx| {
                bar.mark(
                    if broken {
                        BisectVerdict::Bad
                    } else {
                        BisectVerdict::Good
                    },
                    cx,
                );
            });
            cx.run_until_parked();
        }
        bar.read_with(cx, |bar, _| {
            let found = bar.state().and_then(|s| s.found.clone()).expect("found");
            assert_eq!(found.oid, commits[5]);
        });

        bar.update(cx, BisectBar::stop);
        cx.run_until_parked();
        bar.read_with(cx, |bar, _| assert!(bar.state().is_none()));
        assert_eq!(git(root, &["branch", "--show-current"]), "main");
    }
}
