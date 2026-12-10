//! Find Duplicate Commits: changes the current branch has more than once,
//! usually from pulling after a rebase, and taking the extra copies out
//! without changing any file.

use bonsai_git::{DuplicateFix, Duplicates, Head};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use super::conflict_forecast::trunk;
use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

/// The operation's name, as the activity list and undo show it.
pub const REMOVE_DUPLICATES: &str = "Remove Duplicate Commits";

pub enum DuplicatesEvent {
    Done,
}

/// What was checked: the branch, what it was checked against, and
/// whether it has a remote branch to force push to.
#[derive(Clone)]
struct Checked {
    branch: String,
    trunk: String,
    pushed: bool,
    found: Duplicates,
}

pub struct DuplicatesDialog {
    model: Entity<RepositoryModel>,
    checked: Option<Result<Checked, SharedString>>,
    /// While removing, what was checked; once removed, it stays to say
    /// what happened and what's next.
    removing: Option<Checked>,
    removed: Option<Checked>,
    error: Option<SharedString>,
    /// Counts checks, so an older one finishing late is dropped.
    generation: usize,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DuplicatesEvent> for DuplicatesDialog {}

fn short(oid: &bonsai_git::Oid) -> &str {
    &oid.as_str()[..7.min(oid.as_str().len())]
}

impl DuplicatesDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if let RepositoryEvent::OperationFinished { name, error, .. } = event
                    && name.as_ref() == REMOVE_DUPLICATES
                {
                    let removing = this.removing.take();
                    this.error.clone_from(error);
                    if error.is_none() {
                        this.removed = removing;
                    }
                    // The old result is out of date: no Remove until
                    // the branch is checked again.
                    this.checked = None;
                    this.check(cx);
                }
            }),
        ];
        let mut this = Self {
            model,
            checked: None,
            removing: None,
            removed: None,
            error: None,
            generation: 0,
            _subscriptions: subscriptions,
        };
        this.check(cx);
        this
    }

    #[must_use]
    pub fn found(&self) -> Option<&Duplicates> {
        match &self.checked {
            Some(Ok(checked)) => Some(&checked.found),
            _ => None,
        }
    }

    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match &self.checked {
            Some(Err(message)) => Some(message),
            _ => self.error.as_deref(),
        }
    }

    /// Checks the current branch against the main branch.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let model = self.model.read(cx);
        let branch = match model.snapshot().map(|snapshot| &snapshot.head) {
            Some(Head::Branch { name, .. }) => Some(name.clone()),
            _ => None,
        };
        let pushed = model.snapshot().is_some_and(|snapshot| {
            snapshot.branches.iter().any(|b| {
                Some(&b.name) == branch.as_ref() && b.upstream.as_ref().is_some_and(|u| !u.gone)
            })
        });
        let found = match (branch, trunk(model)) {
            (None, _) => Err("Switch to a branch to check it.".to_owned()),
            (_, Err(message)) => Err(message.to_owned()),
            (Some(branch), Ok((trunk, _))) if trunk.refname == format!("refs/heads/{branch}") => {
                Err(format!(
                    "{branch} is the main branch and has no remote branch to check it against."
                ))
            }
            (Some(branch), Ok((trunk, _))) => Ok((branch, trunk)),
        };
        let repository = model.repository().clone();
        let task = cx.background_spawn(async move {
            let (branch, trunk) = found?;
            let found = repository
                .duplicate_commits(&trunk.refname)
                .map_err(|error| error.to_string())?;
            Ok(Checked {
                branch,
                trunk: trunk.shown,
                pushed,
                found,
            })
        });
        cx.spawn(async move |this, cx| {
            let result: Result<Checked, String> = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.checked = Some(result.map_err(SharedString::from));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(checked)) = self.checked.clone() else {
            return;
        };
        if self.removing.is_some()
            || !matches!(
                checked.found.fix,
                DuplicateFix::DropMerge { .. } | DuplicateFix::Rebuild
            )
        {
            return;
        }
        self.error = None;
        self.removed = None;
        let trunk = match trunk(self.model.read(cx)) {
            Ok((trunk, _)) => trunk.refname,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        self.removing = Some(checked.clone());
        self.model.update(cx, |model, cx| {
            model.run(
                REMOVE_DUPLICATES,
                move |repository| repository.remove_duplicate_commits(&trunk, &checked.found),
                cx,
            );
        });
        cx.notify();
    }
}

impl Render for DuplicatesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let muted = c.muted_foreground;
        let mono = theme.fonts.mono.clone();
        let mut body = div().flex().flex_col().gap(px(10.)).text_sm();
        let mut can_remove = false;
        if let Some(removed) = &self.removed {
            let count: usize = removed
                .found
                .groups
                .iter()
                .map(|group| group.copies.len() - 1)
                .sum();
            let copies = if count == 1 { "copy" } else { "copies" };
            let mut text = format!(
                "Removed {count} duplicate {copies} from {}. Undo puts them back.",
                removed.branch
            );
            if removed.pushed {
                text.push_str(
                    " Force push to update the remote branch: pulling first would bring the copies back.",
                );
            }
            body = body.child(div().text_color(c.success).child(text));
        }
        match &self.checked {
            None => body = body.child(div().text_color(muted).child("Checking the branch…")),
            Some(Err(message)) => body = body.child(message.clone()),
            Some(Ok(checked)) => {
                let found = &checked.found;
                let commits = if found.checked == 1 {
                    "commit"
                } else {
                    "commits"
                };
                if found.groups.is_empty() && self.removed.is_none() {
                    body = body.child(format!(
                        "No duplicate commits on {} since {}. Checked {} {commits}.",
                        checked.branch, checked.trunk, found.checked
                    ));
                } else if !found.groups.is_empty() {
                    let count = found.groups.len();
                    body = body.child(if count == 1 {
                        format!(
                            "1 change is on {} more than once, usually from pulling after a rebase.",
                            checked.branch
                        )
                    } else {
                        format!(
                            "{count} changes are on {} more than once, usually from pulling after a rebase.",
                            checked.branch
                        )
                    });
                    let rows = found.groups.iter().enumerate().map(|(index, group)| {
                        let extra = group
                            .copies
                            .iter()
                            .skip(1)
                            .map(|copy| short(&copy.oid))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let hashes =
                            format!("keeps {}, removes {extra}", short(&group.copies[0].oid));
                        div()
                            .id(("duplicates.row", index))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(6.))
                            .py(px(4.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(group.copies[0].summary.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .child(hashes),
                            )
                    });
                    body = body.child(
                        div()
                            .id("duplicates.list")
                            .flex()
                            .flex_col()
                            .max_h(px(240.))
                            .overflow_y_scroll()
                            .children(rows),
                    );
                    let note = match &found.fix {
                        DuplicateFix::DropMerge { keep } => {
                            can_remove = true;
                            format!(
                                "Bonsai takes the branch back to {}, before the merge that brought the copies in. Files stay exactly as they are and no commit is rewritten.",
                                short(keep)
                            )
                        }
                        DuplicateFix::Rebuild => {
                            can_remove = true;
                            "Bonsai rebuilds the branch on the same base with one copy of each change, and only keeps the result if every file comes out the same. Merges on the branch are flattened, and commits after the first copy get new hashes.".to_owned()
                        }
                        DuplicateFix::None(why) => why.clone(),
                    };
                    let note = if can_remove && checked.pushed {
                        format!("{note} You'll need to force push afterwards.")
                    } else {
                        note
                    };
                    body = body.child(div().text_xs().text_color(muted).child(note));
                }
                for (first, second) in &found.similar {
                    body = body.child(div().text_xs().text_color(muted).child(format!(
                        "“{}” is on the branch twice ({} and {}) but changes different things each time, usually from a conflict resolved while rebasing.",
                        first.summary,
                        short(&first.oid),
                        short(&second.oid)
                    )));
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(12.))
            .child(dialog_title("duplicates.title", cx).child("Find Duplicate Commits"))
            .child(dialog_description("duplicates.description", cx).child(
                "Finds changes the current branch has more than once since the main branch, and takes the extra copies out without changing any file.",
            ))
            .child(body)
            .when_some(self.error.clone(), |column, error| {
                column.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(div().flex_1())
                    .child(
                        Button::new("duplicates.close")
                            .variant(ButtonVariant::Outline)
                            .label("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DuplicatesEvent::Done))),
                    )
                    .when(can_remove, |footer| {
                        footer.child(
                            Button::new("duplicates.remove")
                                .label(if self.removing.is_some() {
                                    "Removing…"
                                } else {
                                    "Remove Duplicates"
                                })
                                .disabled(self.removing.is_some())
                                .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                        )
                    }),
            )
    }
}
