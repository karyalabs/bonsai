//! Fix Authors in History: pick the names and emails to replace, type the
//! new one, review what changes, rewrite with a safety backup, then force
//! push the rewritten branches or restore the backup.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use bonsai_git::{AuthorReport, AuthorScan, AuthorStep, HistoryIdentity, Identity, Repository};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    confirm::Confirm,
    purge_sheet::{callout, noun, pill, refs_noun, rewritten_by_remote, short_ref, stat, stepper},
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

const STEPS: [&str; 3] = ["Choose people", "Review", "Rewrite"];

/// A `.mailmap` change: the closing title and note, or Git's error.
type MailmapOutcome = Result<(&'static str, SharedString), String>;

/// Saves `.mailmap` first, so Undo puts it back.
fn mailmap_backup() -> UndoHints {
    UndoHints {
        backup: vec![PathBuf::from(".mailmap")],
        ..UndoHints::default()
    }
}

/// A finished force push: the remote and Git's error, if any.
type PushOutcome = (String, Result<(), String>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorsEvent {
    Dismissed,
}

#[derive(Clone, Debug)]
pub enum Phase {
    Pick,
    Scanning,
    Preview(AuthorScan),
    Running,
    Restoring,
    /// Writing `.mailmap`.
    Mapping,
    Done(AuthorReport),
    Failed(SharedString),
    Restored(usize),
    /// Written to `.mailmap`: what the closing note says.
    Mapped(&'static str, SharedString),
    /// Asks before restoring `bundle`; Cancel goes back to `back`.
    ConfirmRestore {
        bundle: PathBuf,
        back: Box<Phase>,
    },
}

pub struct AuthorsSheet {
    model: Entity<RepositoryModel>,
    backup_dir: PathBuf,
    phase: Phase,
    /// Every identity in history, once read.
    identities: Option<Result<Vec<HistoryIdentity>, SharedString>>,
    selected: BTreeSet<Identity>,
    /// How history shows each identity, where a mailmap changes it.
    shown_as: BTreeMap<Identity, Identity>,
    /// A `.mailmap` change's outcome, picked up when it finishes.
    mapped: Arc<Mutex<Option<MailmapOutcome>>>,
    name: Entity<InputState>,
    email: Entity<InputState>,
    /// The repository's name, typed to confirm the rewrite.
    confirm: Entity<InputState>,
    outcome: Arc<Mutex<Option<Result<AuthorReport, String>>>>,
    step: Arc<Mutex<Option<AuthorStep>>>,
    restored: Arc<Mutex<Option<Result<usize, String>>>>,
    pushed: Arc<Mutex<Vec<PushOutcome>>>,
    /// Push results per remote: `None` while pushing.
    pushes: BTreeMap<String, Option<Result<(), SharedString>>>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AuthorsEvent> for AuthorsSheet {}

impl AuthorsSheet {
    pub fn new(
        model: Entity<RepositoryModel>,
        backup_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("New name"));
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("New email"));
        let confirm = cx.new(|cx| InputState::new(window, cx).placeholder("Repository name"));
        let subscriptions = vec![
            cx.subscribe_in(&confirm, window, |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.rewrite(cx),
                _ => {}
            }),
            cx.subscribe_in(&name, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&email, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if let RepositoryEvent::OperationFinished { error, .. } = event {
                    this.pick_up_outcome(cx);
                    // It failed before writing anything, such as saving
                    // the file for Undo.
                    if matches!(this.phase, Phase::Mapping)
                        && let Some(error) = error
                        && this.mapped.lock().is_ok_and(|slot| slot.is_none())
                    {
                        this.phase = Phase::Failed(error.clone());
                        cx.notify();
                    }
                }
            }),
        ];
        let mut this = Self {
            model,
            backup_dir,
            phase: Phase::Pick,
            identities: None,
            selected: BTreeSet::new(),
            shown_as: BTreeMap::new(),
            mapped: Arc::new(Mutex::new(None)),
            name,
            email,
            confirm,
            outcome: Arc::new(Mutex::new(None)),
            step: Arc::new(Mutex::new(None)),
            restored: Arc::new(Mutex::new(None)),
            pushed: Arc::new(Mutex::new(Vec::new())),
            pushes: BTreeMap::new(),
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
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

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.repository(cx);
        let read = cx.background_spawn(async move {
            let identities = repository.history_identities();
            let shown_as = identities.as_ref().ok().map(|list| {
                let plain: Vec<Identity> = list.iter().map(|i| i.identity.clone()).collect();
                repository.mailmap_names(&plain).map_or_else(
                    |_| BTreeMap::new(),
                    |shown| {
                        plain
                            .into_iter()
                            .zip(shown)
                            .filter(|(identity, shown)| identity != shown)
                            .collect::<BTreeMap<_, _>>()
                    },
                )
            });
            (
                identities,
                shown_as.unwrap_or_default(),
                repository.current_identity().ok().flatten(),
            )
        });
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let (identities, shown_as, current) = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(current) = current {
                    this.name
                        .update(cx, |input, cx| input.set_value(current.name, window, cx));
                    this.email
                        .update(cx, |input, cx| input.set_value(current.email, window, cx));
                }
                this.identities = Some(identities.map_err(|e| e.to_string().into()));
                this.shown_as = shown_as;
                cx.notify();
            });
        }));
    }

    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(
            self.phase,
            Phase::Running | Phase::Scanning | Phase::Restoring | Phase::Mapping
        )
    }

    /// The identity history gets in place of the chosen ones.
    #[must_use]
    pub fn replacement(&self, cx: &gpui_kit::App) -> Identity {
        Identity::new(
            self.name.read(cx).value().trim(),
            self.email.read(cx).value().trim(),
        )
    }

    /// The chosen identities, leaving out the replacement itself.
    fn chosen(&self, cx: &gpui_kit::App) -> Vec<Identity> {
        let to = self.replacement(cx);
        self.selected
            .iter()
            .filter(|i| **i != to)
            .cloned()
            .collect()
    }

    fn can_preview(&self, cx: &gpui_kit::App) -> bool {
        let to = self.replacement(cx);
        !self.chosen(cx).is_empty()
            && !to.name.is_empty()
            && to.email.contains('@')
            && ![&to.name, &to.email].iter().any(|s| s.contains(['<', '>']))
    }

    pub fn toggle(&mut self, identity: Identity, cx: &mut Context<Self>) {
        if !self.selected.remove(&identity) {
            self.selected.insert(identity);
        }
        cx.notify();
    }

    /// Counts what the rewrite would change and shows the review.
    pub fn preview(&mut self, cx: &mut Context<Self>) {
        if !self.can_preview(cx) {
            return;
        }
        let from = self.chosen(cx);
        self.phase = Phase::Scanning;
        let repository = self.repository(cx);
        let scan = cx.background_spawn(async move { repository.author_rewrite_scan(&from) });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.phase = match result {
                    Ok(scan) => Phase::Preview(scan),
                    Err(error) => Phase::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether any picked identity already shows as someone else.
    fn any_combined(&self) -> bool {
        self.selected.iter().any(|i| self.shown_as.contains_key(i))
    }

    /// Shows the picked identities as the replacement in history by
    /// writing `.mailmap`, rewriting nothing.
    pub fn combine(&mut self, cx: &mut Context<Self>) {
        if !self.can_preview(cx) {
            return;
        }
        let from = self.chosen(cx);
        let to = self.replacement(cx);
        let mapped = self.mapped.clone();
        self.phase = Phase::Mapping;
        self.model.update(cx, |model, cx| {
            model.run_with(
                "Combine authors in .mailmap",
                mailmap_backup(),
                move |repository| {
                    let result = repository
                        .combine_in_mailmap(&to, &from)
                        .map(|count| {
                            let who = noun(count, "this identity", "these identities");
                            // Another mailmap Git reads can win, and `to`
                            // may itself be shown as someone else.
                            let mut asked = from.clone();
                            asked.push(to.clone());
                            match repository.mailmap_names(&asked) {
                                Ok(shown) if shown.last().is_some_and(|me| *me != to) => (
                                    "Partly Combined",
                                    SharedString::from(format!(
                                        "Bonsai wrote {who} into .mailmap, but a mailmap line shows {to} itself as {}, so history shows that instead. Undo puts .mailmap back.",
                                        shown.last().map_or_default(ToString::to_string)
                                    )),
                                ),
                                Ok(shown) if shown.iter().any(|shown| *shown != to) => (
                                    "Partly Combined",
                                    SharedString::from(format!(
                                        "Bonsai wrote {who} into .mailmap, but another mailmap Git reads (mailmap.file or mailmap.blob) still shows some of them differently. Undo puts .mailmap back."
                                    )),
                                ),
                                Ok(_) => (
                                    "Combined in .mailmap",
                                    SharedString::from(format!(
                                        "History now shows {who} as {to}. Nothing was rewritten: commit .mailmap from Changes to share it, or Undo."
                                    )),
                                ),
                                Err(error) => (
                                    "Combined in .mailmap",
                                    SharedString::from(format!(
                                        "Bonsai wrote {who} into .mailmap, but couldn't check how history shows them: {error}"
                                    )),
                                ),
                            }
                        })
                        .map_err(|e| e.to_string());
                    if let Ok(mut slot) = mapped.lock() {
                        *slot = Some(result);
                    }
                    Ok(())
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Takes the picked identities out of `.mailmap`.
    pub fn separate(&mut self, cx: &mut Context<Self>) {
        let from: Vec<Identity> = self.selected.iter().cloned().collect();
        let mapped = self.mapped.clone();
        self.phase = Phase::Mapping;
        self.model.update(cx, |model, cx| {
            model.run_with(
                "Separate authors in .mailmap",
                mailmap_backup(),
                move |repository| {
                    let result = repository
                        .separate_in_mailmap(&from)
                        .map(|separated| {
                            // Couldn't check: say what was done.
                            let still = repository.mailmap_names(&from).map_or(0, |shown| {
                                shown
                                    .iter()
                                    .zip(&from)
                                    .filter(|(shown, identity)| shown != identity)
                                    .count()
                            });
                            let others = if separated.whole_emails > 0 {
                                " Some lines were for a whole email, so other names with that email show as recorded too."
                            } else {
                                ""
                            };
                            match (separated.removed, still) {
                                (0, 0) => ("Already Separate", "History already shows them as recorded.".into()),
                                (0, _) => ("Still Combined", "Their lines aren't in this repository's .mailmap: another mailmap Git reads (mailmap.file or mailmap.blob) combines them.".into()),
                                (_, 0) => ("Separated in .mailmap", SharedString::from(format!("History shows them as recorded again.{others} Commit .mailmap from Changes to share it, or Undo."))),
                                _ => ("Partly Separated", SharedString::from(format!("Bonsai took their lines out of .mailmap, but another mailmap Git reads (mailmap.file or mailmap.blob) still combines some of them.{others}"))),
                            }
                        })
                        .map_err(|e| e.to_string());
                    if let Ok(mut slot) = mapped.lock() {
                        *slot = Some(result);
                    }
                    Ok(())
                },
                cx,
            );
        });
        cx.notify();
    }

    pub fn rewrite(&mut self, cx: &mut Context<Self>) {
        let Phase::Preview(scan) = &self.phase else {
            return;
        };
        if !scan.blockers.is_empty() || !scan.found() || !self.confirmed(cx) {
            return;
        }
        self.phase = Phase::Running;
        let from = self.chosen(cx);
        let to = self.replacement(cx);
        let backup_dir = self.backup_dir.clone();
        let outcome = self.outcome.clone();
        let step = self.step.clone();
        self.model.update(cx, |model, cx| {
            model.run_with(
                "Fix authors in history",
                UndoHints {
                    irreversible: true,
                    ..UndoHints::default()
                },
                move |repository| {
                    let report = repository
                        .rewrite_authors(&from, &to, &backup_dir, &|s| {
                            if let Ok(mut slot) = step.lock() {
                                *slot = Some(s);
                            }
                        })
                        .map_err(|e| e.to_string());
                    if let Ok(mut slot) = outcome.lock() {
                        *slot = Some(report);
                    }
                    // The sheet shows the outcome, success or not.
                    Ok(())
                },
                cx,
            );
        });
        // Redraw the step while the rewrite runs.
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
        if let Some(mapped) = self.mapped.lock().ok().and_then(|mut slot| slot.take()) {
            self.phase = match mapped {
                Ok((title, note)) => Phase::Mapped(title, note),
                Err(error) => Phase::Failed(error.into()),
            };
        }
        if let Some(outcome) = self.outcome.lock().ok().and_then(|mut slot| slot.take()) {
            self.phase = match outcome {
                Ok(report) => Phase::Done(report),
                Err(error) => Phase::Failed(error.into()),
            };
        }
        if let Some(restored) = self.restored.lock().ok().and_then(|mut slot| slot.take()) {
            self.phase = match restored {
                Ok(count) => Phase::Restored(count),
                Err(error) => Phase::Failed(error.into()),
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
    /// its commit before the rewrite.
    pub fn push_remote(&mut self, remote: String, cx: &mut Context<Self>) {
        let Phase::Done(report) = &self.phase else {
            return;
        };
        let remotes = self.remote_names(cx);
        let Some(branches) = rewritten_by_remote(&report.refs, &remotes).remove(&remote) else {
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

    /// Restores a backup bundle: the one this rewrite wrote, or one the
    /// user picks.
    pub fn restore(&mut self, bundle: PathBuf, cx: &mut Context<Self>) {
        let slot = self.restored.clone();
        self.phase = Phase::Restoring;
        self.model.update(cx, |model, cx| {
            model.run(
                "Restore from backup",
                move |repository| {
                    let restored = repository
                        .restore_backup(&bundle)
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
        cx.emit(AuthorsEvent::Dismissed);
    }

    fn render_list(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let note = |text: SharedString| {
            div()
                .p(px(8.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let identities = match &self.identities {
            None => return note("Reading history…".into()),
            Some(Err(error)) => {
                return note(format!("Bonsai couldn't read history: {error}").into());
            }
            Some(Ok(list)) if list.is_empty() => {
                return note("This repository has no commits yet.".into());
            }
            Some(Ok(list)) => list,
        };
        let mut rows = div()
            .id("authors.list")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(4.));
        for (i, found) in identities.iter().enumerate() {
            let identity = found.identity.clone();
            let checked = self.selected.contains(&identity);
            rows = rows.child(
                div()
                    .id(("authors.row", i))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(6.))
                    .py(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|this| this.bg(c.muted))
                    .on_click({
                        let identity = identity.clone();
                        cx.listener(move |this, _, _, cx| this.toggle(identity.clone(), cx))
                    })
                    .child(
                        div()
                            .id(("authors.check-wrap", i))
                            .flex_none()
                            // The row toggles too; stop the click there so it counts once.
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                Checkbox::new(("authors.check", i))
                                    .checked(checked)
                                    .aria_label(identity.to_string())
                                    .on_change({
                                        let identity = identity.clone();
                                        cx.listener(move |this, _, _, cx| {
                                            this.toggle(identity.clone(), cx);
                                        })
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_baseline()
                            .gap(px(6.))
                            .child(div().text_sm().flex_none().child(identity.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(c.muted_foreground)
                                    .child(identity.email.clone()),
                            )
                            .when_some(self.shown_as.get(&identity), |this, shown| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .px(px(6.))
                                        .rounded(px(4.))
                                        .bg(c.muted)
                                        .text_color(c.muted_foreground)
                                        .child(if shown.name == identity.name {
                                            format!("Shown as {}", shown.email)
                                        } else {
                                            format!("Shown as {}", shown.name)
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(counts(found.commits, found.tags)),
                    ),
            );
        }
        rows.into_any_element()
    }

    fn render_pick(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let chosen = self.chosen(cx).len();
        let field = |label: &str, input: &Entity<InputState>| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child(label.to_owned()),
                )
                .child(Input::new(input).aria_label(label.to_owned()))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("authors.title", cx).child("Fix Authors in History"))
            .child(stepper(&STEPS, 0, &theme))
            .child(dialog_description("authors.description", cx).child(
                "Pick the names and emails that are one person, such as a work email used in a personal project. Show them as one in .mailmap, or replace them on every commit and tag.",
            ))
            .child(
                div()
                    .h(px(240.))
                    .border_1()
                    .border_color(c.border)
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(self.render_list(&theme, cx)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(field("Show as or replace with name", &self.name))
                    .child(field("and email", &self.email)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(c.muted)
                    .child(lucide(LucideIcon::Users).size(px(14.)).flex_none().text_color(c.muted_foreground))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child("Without rewriting: .mailmap makes history, blame and insights show them as one person. Commit it to share it."),
                    )
                    .when(self.any_combined(), |this| {
                        this.child(
                            Button::new("authors.separate")
                                .variant(ButtonVariant::Ghost)
                                .label("Separate Again")
                                .on_click(cx.listener(|this, _, _, cx| this.separate(cx))),
                        )
                    })
                    .child(
                        Button::new("authors.combine")
                            .variant(ButtonVariant::Outline)
                            .label("Combine in .mailmap")
                            .disabled(!self.can_preview(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.combine(cx))),
                    ),
            )
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("authors.restore")
                            .variant(ButtonVariant::Ghost)
                            .label("Restore a Backup…")
                            .on_click(cx.listener(|this, _, _, cx| this.choose_backup(cx))),
                    )
                    .child(
                        Button::new("authors.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        Button::new("authors.next")
                            .label(if chosen > 1 {
                                format!("Rewrite {chosen} Identities…")
                            } else {
                                "Rewrite History…".to_owned()
                            })
                            .disabled(!self.can_preview(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.preview(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_preview(&self, scan: &AuthorScan, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let ready = scan.blockers.is_empty() && scan.found();
        let name = self.repository_name(cx);
        let can_rewrite = ready && self.confirmed(cx);
        let to = self.replacement(cx);
        let label = |text: &str| {
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(c.muted_foreground)
                .child(text.to_owned())
        };
        let refs: Vec<String> = scan.refs.iter().map(|r| short_ref(r)).collect();
        let extra = refs.len().saturating_sub(12);
        let changes = self.chosen(cx).into_iter().map(|from| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_sm()
                .child(div().min_w_0().truncate().child(from.to_string()))
                .child(
                    lucide(LucideIcon::ArrowRight)
                        .size(px(12.))
                        .flex_none()
                        .text_color(c.muted_foreground),
                )
                .child(div().min_w_0().truncate().child(to.to_string()))
        });
        let pushed = scan.refs.iter().any(|r| r.starts_with("refs/remotes/"));
        let mut warnings = vec![
            "Commit hashes change from the first changed commit onward, and signatures on rewritten commits and tags are dropped.",
            "Bonsai saves a backup of every branch and tag first, and never pushes on its own.",
        ];
        if pushed {
            warnings.push(
                "Some of these commits are already on a remote. After the rewrite, those branches need a force push, and anyone who pulled them should clone again.",
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("authors.title", cx).child("Fix Authors in History"))
            .child(stepper(&STEPS, 1, &theme))
            .when(!scan.found(), |this| {
                this.child(
                    dialog_description("authors.none", cx).child(
                        "No commit or tag in this repository's history has those identities.",
                    ),
                )
            })
            .when(scan.found(), |this| {
                this.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(stat(
                            scan.commits,
                            noun(scan.commits, "commit to change", "commits to change"),
                            &theme,
                        ))
                        .child(stat(
                            scan.tags,
                            noun(scan.tags, "tag to change", "tags to change"),
                            &theme,
                        ))
                        .child(stat(scan.refs.len(), refs_noun(&scan.refs), &theme)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Changes"))
                        .children(changes),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Branches and tags"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(4.))
                                .children(refs.into_iter().take(12).map(|r| pill(r, &theme)))
                                .when(extra > 0, |this| {
                                    this.child(
                                        div()
                                            .text_xs()
                                            .text_color(c.muted_foreground)
                                            .child(format!("and {extra} more")),
                                    )
                                }),
                        ),
                )
                .child(callout(
                    LucideIcon::TriangleExclamationPoint,
                    c.warning,
                    &warnings,
                    &theme,
                ))
            })
            .children(scan.blockers.iter().map(|b| {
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
                    .child(b.authors_message())
            }))
            .when(ready, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .text_sm()
                        .child(format!("Type {name} to confirm."))
                        .child(Input::new(&self.confirm).aria_label("Repository name")),
                )
            })
            .child(
                Confirm::new(
                    "authors",
                    "Rewrite History",
                    |this: &mut Self, _, cx| {
                        this.phase = Phase::Pick;
                        cx.notify();
                    },
                    |this, _, cx| this.rewrite(cx),
                )
                .cancel_label("Back")
                .enabled(can_rewrite)
                .footer(cx),
            )
            .into_any_element()
    }

    fn render_done(&self, report: &AuthorReport, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let remotes = self.remote_names(cx);
        let by_remote = rewritten_by_remote(&report.refs, &remotes);
        let backup = report.backup.clone();
        let to = self.replacement(cx);
        let mut pushes = div().flex().flex_col().gap(px(6.));
        for (remote, branches) in &by_remote {
            let names = branches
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
                    .child(div().min_w_0().child(format!("{remote}: {names}")))
                    .child(match self.pushes.get(remote) {
                        None => Button::new(SharedString::from(format!("authors.push.{remote}")))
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
                    .child(dialog_title("authors.title", cx).child("Authors Fixed")),
            )
            .child(div().text_sm().child(format!(
                "{} commits rewritten. {} author, committer and tagger entries now say {to}.",
                report.commits_rewritten, report.lines_changed
            )))
            .child(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!("Backup: {}", backup.display())),
            )
            .when(!by_remote.is_empty(), |this| {
                this.child(div().text_sm().child(
                    "These remote branches still have the old commits. Force push to replace them; the lease stops if someone pushed since your last fetch.",
                ))
                .child(pushes)
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("authors.reveal")
                            .variant(ButtonVariant::Ghost)
                            .label("Show Backup")
                            .on_click({
                                let backup = backup.clone();
                                move |_, _, cx| cx.reveal_path(&backup)
                            }),
                    )
                    .child(
                        Button::new("authors.undo")
                            .variant(ButtonVariant::Outline)
                            .label("Restore Original History")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ask_restore(backup.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new("authors.done")
                            .label("Done")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_running(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let step = self.step.lock().ok().and_then(|s| *s);
        let order = [
            (
                AuthorStep::Backup,
                "Save a backup of every branch, tag and lost commit",
            ),
            (AuthorStep::Rewrite, "Rewrite history"),
            (AuthorStep::Cleanup, "Expire reflogs and remove old objects"),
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
            .child(dialog_title("authors.title", cx).child("Fix Authors in History"))
            .child(stepper(&STEPS, 2, theme))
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
}

impl AuthorsSheet {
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
            .child(dialog_title("authors.title", cx).child("Restore from Backup?"))
            .child(dialog_description("authors.restore-description", cx).child(format!(
                "Every branch, tag and remote branch in {file} goes back to where the backup has it. Commits made on them since the backup are no longer on those branches, though Recover Lost Commits can still find them."
            )))
            .child(
                Confirm::new(
                    "authors.restore",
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

/// "3 commits", "1 tag", or "3 commits · 1 tag".
fn counts(commits: usize, tags: usize) -> String {
    let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    match (commits, tags) {
        (_, 0) => plural(commits, "commit"),
        (0, _) => plural(tags, "tag"),
        _ => format!("{} · {}", plural(commits, "commit"), plural(tags, "tag")),
    }
}

impl Render for AuthorsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let status = |text: &str, cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(dialog_title("authors.title", cx).child("Fix Authors in History"))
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
                .child(dialog_title("authors.title", cx).child(title.to_owned()))
                .child(div().text_sm().child(text))
                .child(
                    dialog_footer(cx).child(
                        Button::new("authors.close")
                            .label("Close")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
                )
                .into_any_element()
        };
        let body = match self.phase.clone() {
            Phase::Pick => self.render_pick(cx),
            Phase::Scanning => status("Looking through history…", cx),
            Phase::Mapping => status("Updating .mailmap…", cx),
            Phase::Restoring => status("Restoring the backup…", cx),
            Phase::Running => self.render_running(&theme, cx),
            Phase::Preview(scan) => self.render_preview(&scan, cx),
            Phase::Done(report) => self.render_done(&report, cx),
            Phase::Failed(error) => closing("Fixing Authors Failed", error, cx),
            Phase::ConfirmRestore { bundle, back } => self.render_confirm_restore(&bundle, *back, cx),
            Phase::Mapped(title, note) => closing(title, note, cx),
            Phase::Restored(count) => closing(
                "History Restored",
                format!(
                    "{count} branches, tags and remote branches are back where they were before the rewrite."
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

    #[gpui_kit::test]
    fn rewrites_the_picked_identity_and_restores(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@home.example"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "a").unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.name=Ada Work",
                "-c",
                "user.email=ada@corp.example",
                "commit",
                "-qm",
                "first",
            ],
        );
        let before = git(root, &["rev-parse", "HEAD"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let backups = tempfile::tempdir().unwrap();
        let backup_dir = backups.path().to_path_buf();
        let (sheet, cx) = cx
            .add_window_view(|window, cx| AuthorsSheet::new(model.clone(), backup_dir, window, cx));
        cx.run_until_parked();
        sheet.update(cx, |sheet, cx| {
            assert_eq!(
                sheet.replacement(cx),
                Identity::new("Ada", "ada@home.example"),
                "prefilled from the repository's identity"
            );
            sheet.toggle(Identity::new("Ada Work", "ada@corp.example"), cx);
            sheet.preview(cx);
        });
        cx.run_until_parked();
        sheet.update(cx, |sheet, cx| {
            let Phase::Preview(scan) = sheet.phase() else {
                panic!("expected the review, got {:?}", sheet.phase());
            };
            assert_eq!(scan.commits, 1);
            sheet.rewrite(cx);
            assert!(
                matches!(sheet.phase(), Phase::Preview(_)),
                "the rewrite waits for the repository's name"
            );
        });
        let confirm = sheet.read_with(cx, |sheet, _| sheet.confirm.clone());
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        confirm.update_in(cx, |input, window, cx| input.set_value(name, window, cx));
        sheet.update(cx, AuthorsSheet::rewrite);
        cx.run_until_parked();
        assert_eq!(
            git(root, &["log", "-1", "--format=%an <%ae>"]).trim(),
            "Ada <ada@home.example>"
        );
        assert_eq!(
            model.read_with(cx, |model, _| model.undo_name().map(str::to_owned)),
            None,
            "git gc removed the old commits, so the backup is the way back, not Undo"
        );
        let backup = sheet.update(cx, |sheet, _| match sheet.phase() {
            Phase::Done(report) => report.backup.clone(),
            other => panic!("expected done, got {other:?}"),
        });
        sheet.update(cx, |sheet, cx| {
            sheet.ask_restore(backup, cx);
            assert!(matches!(sheet.phase(), Phase::ConfirmRestore { .. }));
        });
        sheet.update(cx, |sheet, cx| {
            let Phase::ConfirmRestore { bundle, .. } = sheet.phase().clone() else {
                unreachable!()
            };
            sheet.restore(bundle, cx);
        });
        cx.run_until_parked();
        assert_eq!(git(root, &["rev-parse", "HEAD"]), before);
        sheet.update(cx, |sheet, _| {
            assert!(matches!(sheet.phase(), Phase::Restored(_)));
        });
    }

    #[gpui_kit::test]
    fn combines_in_mailmap_without_rewriting(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@home.example"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        git(root, &["commit", "-q", "--allow-empty", "-m", "home"]);
        git(
            root,
            &[
                "-c",
                "user.name=Ada Work",
                "-c",
                "user.email=ada@corp.example",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "work",
            ],
        );
        let before = git(root, &["rev-parse", "HEAD"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let backups = tempfile::tempdir().unwrap();
        let backup_dir = backups.path().to_path_buf();
        let (sheet, cx) = cx
            .add_window_view(|window, cx| AuthorsSheet::new(model.clone(), backup_dir, window, cx));
        cx.run_until_parked();
        let work = Identity::new("Ada Work", "ada@corp.example");
        sheet.update(cx, |sheet, cx| {
            sheet.toggle(work.clone(), cx);
            assert!(!sheet.any_combined());
            sheet.combine(cx);
        });
        cx.run_until_parked();
        sheet.update(cx, |sheet, _| {
            assert!(
                matches!(sheet.phase(), Phase::Mapped("Combined in .mailmap", _)),
                "{:?}",
                sheet.phase()
            );
        });
        assert_eq!(
            git(root, &["rev-parse", "HEAD"]),
            before,
            "nothing rewritten"
        );
        assert_eq!(
            model.read_with(cx, |model, _| model.undo_name().map(str::to_owned)),
            Some("Combine authors in .mailmap".to_owned()),
            "Undo puts .mailmap back"
        );
        model.update(cx, |model, cx| assert!(model.undo(cx)));
        cx.run_until_parked();
        assert!(
            !root.join(".mailmap").exists(),
            "Undo takes the new file away"
        );
        model.update(cx, |model, cx| assert!(model.redo(cx)));
        cx.run_until_parked();
        assert!(root.join(".mailmap").exists());
        assert_eq!(
            git(root, &["log", "-1", "--use-mailmap", "--format=%aN <%aE>"]).trim(),
            "Ada <ada@home.example>"
        );

        // Opened again, the identity says how it's shown, and can be split.
        let backup_dir = backups.path().to_path_buf();
        let (again, cx) = cx
            .add_window_view(|window, cx| AuthorsSheet::new(model.clone(), backup_dir, window, cx));
        cx.run_until_parked();
        again.update(cx, |sheet, cx| {
            assert_eq!(
                sheet.shown_as.get(&work),
                Some(&Identity::new("Ada", "ada@home.example"))
            );
            sheet.toggle(work.clone(), cx);
            assert!(sheet.any_combined());
            sheet.separate(cx);
        });
        cx.run_until_parked();
        again.update(cx, |sheet, _| {
            assert!(matches!(
                sheet.phase(),
                Phase::Mapped("Separated in .mailmap", _)
            ));
        });
        assert_eq!(
            git(root, &["log", "-1", "--use-mailmap", "--format=%aN"]).trim(),
            "Ada Work"
        );
        // Separating again changes nothing, so there's nothing to undo.
        again.update(cx, |sheet, cx| {
            sheet.phase = Phase::Pick;
            sheet.separate(cx);
        });
        cx.run_until_parked();
        again.update(cx, |sheet, _| {
            assert!(
                matches!(sheet.phase(), Phase::Mapped("Already Separate", _)),
                "{:?}",
                sheet.phase()
            );
        });
        // So Undo undoes the real separate, bringing the line back.
        model.update(cx, |model, cx| assert!(model.undo(cx)));
        cx.run_until_parked();
        assert!(
            std::fs::read_to_string(root.join(".mailmap"))
                .unwrap()
                .contains("ada@corp.example"),
            "the last undo is still the real change"
        );
    }
}
