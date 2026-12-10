//! Clean Up Branches: local branches that are merged, or whose upstream is
//! gone, offered for deletion together.

use std::collections::{BTreeSet, HashMap};

use bonsai_git::{CancelToken, Head, StaleBranch, StaleReason};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    files::byte_size,
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

pub enum CleanUpEvent {
    /// Deleting started, or the user dismissed the dialog.
    Done,
}

enum Status {
    Loading,
    Ready(Vec<StaleBranch>),
    Failed(SharedString),
}

pub struct CleanUpDialog {
    model: Entity<RepositoryModel>,
    /// The branch merged branches are measured against.
    base: String,
    status: Status,
    selected: BTreeSet<String>,
    /// Room each branch alone holds, once measured.
    sizes: HashMap<String, u64>,
    sizes_cancel: Option<CancelToken>,
}

impl Drop for CleanUpDialog {
    fn drop(&mut self) {
        if let Some(cancel) = self.sizes_cancel.take() {
            cancel.cancel();
        }
    }
}

impl EventEmitter<CleanUpEvent> for CleanUpDialog {}

/// The main branch: `main`, `master`, `trunk` or `develop`, or else the
/// current branch.
fn base_branch(model: &RepositoryModel) -> Option<String> {
    let snapshot = model.snapshot()?;
    ["main", "master", "trunk", "develop"]
        .into_iter()
        .find(|name| snapshot.branches.iter().any(|b| b.name == *name))
        .map(str::to_owned)
        .or_else(|| match &snapshot.head {
            Head::Branch { name, .. } => Some(name.clone()),
            Head::Detached { .. } => None,
        })
}

impl CleanUpDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let base = base_branch(model.read(cx)).unwrap_or_else(|| "main".to_owned());
        let mut this = Self {
            model,
            base,
            status: Status::Loading,
            selected: BTreeSet::new(),
            sizes: HashMap::new(),
            sizes_cancel: None,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let base = self.base.clone();
        let task = cx.background_spawn(async move { repository.stale_branches(&base) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(branches) => {
                        // Branches whose work is in the base are safe to
                        // delete; the rest may hold unmerged work, so
                        // they start unticked.
                        this.selected = branches
                            .iter()
                            .filter(|b| {
                                matches!(b.reason, StaleReason::Merged | StaleReason::ChangesInBase)
                            })
                            .map(|b| b.name.clone())
                            .collect();
                        let names = branches.iter().map(|b| b.name.clone()).collect();
                        this.measure_sizes(names, cx);
                        Status::Ready(branches)
                    }
                    Err(error) => Status::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Measures what each branch alone holds, after the list shows.
    fn measure_sizes(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        if names.is_empty() {
            return;
        }
        let cancel = CancelToken::new();
        self.sizes_cancel = Some(cancel.clone());
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let cancel = cancel.clone();
            async move { repository.disk_usage(Some(&names), Some(&cancel)) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if let Ok(usage) = result {
                    this.sizes = usage
                        .branches
                        .into_iter()
                        .map(|branch| (branch.name, branch.bytes))
                        .collect();
                }
                this.sizes_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// The room `name` alone holds, when measured and more than nothing.
    #[must_use]
    pub fn size(&self, name: &str) -> Option<u64> {
        self.sizes.get(name).copied()
    }

    #[must_use]
    pub fn branches(&self) -> &[StaleBranch] {
        match &self.status {
            Status::Ready(branches) => branches,
            _ => &[],
        }
    }

    #[must_use]
    pub fn selected(&self) -> &BTreeSet<String> {
        &self.selected
    }

    pub fn toggle(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.selected.remove(name) {
            self.selected.insert(name.to_owned());
        }
        cx.notify();
    }

    /// Deletes the ticked branches in one undoable operation.
    pub fn delete(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = self.selected.iter().cloned().collect();
        if names.is_empty() {
            return;
        }
        let name = match names.as_slice() {
            [one] => format!("Delete {one}"),
            many => format!("Delete {} branches", many.len()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    names
                        .iter()
                        .try_for_each(|name| repository.delete_branch(name, true))
                },
                cx,
            );
        });
        cx.emit(CleanUpEvent::Done);
    }
}

impl Render for CleanUpDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let base = self.base.clone();
        let body = match &self.status {
            Status::Loading => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Looking for branches…")
                .into_any_element(),
            Status::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Status::Ready(branches) if branches.is_empty() => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(format!(
                    "Nothing to clean up. Every other branch has work that isn't in {base}."
                ))
                .into_any_element(),
            Status::Ready(branches) => div()
                .id("clean-up.list")
                .max_h(px(320.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(branches.iter().enumerate().map(|(i, branch)| {
                    let name = branch.name.clone();
                    let checked = self.selected.contains(&name);
                    let into = branch.into.as_deref().unwrap_or(&base);
                    let detail = match branch.reason {
                        StaleReason::Merged => format!("Merged into {into}"),
                        StaleReason::ChangesInBase => {
                            format!("Its changes are in {into}, as after a squash merge")
                        }
                        StaleReason::PatchInBase => format!(
                            "A commit in {into} makes the same change, but {into} has changed it since"
                        ),
                        StaleReason::UpstreamGone => {
                            "Deleted on the remote; may have unmerged commits".to_owned()
                        }
                    };
                    // A commit or two isn't worth a mention.
                    let size = self
                        .sizes
                        .get(&branch.name)
                        .filter(|&&bytes| bytes >= 16 * 1024)
                        .map(|&bytes| format!("{} only on it", byte_size(bytes)));
                    let warn = matches!(
                        branch.reason,
                        StaleReason::UpstreamGone | StaleReason::PatchInBase
                    );
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .py(px(6.))
                        .child(
                            Checkbox::new(("clean-up.branch", i))
                                .checked(checked)
                                .aria_label(SharedString::from(name.clone()))
                                .on_change(cx.listener(move |this, _: &bool, _, cx| {
                                    this.toggle(&name, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(div().text_sm().truncate().child(branch.name.clone()))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(4.))
                                        .text_xs()
                                        .child(
                                            div()
                                                .text_color(if warn {
                                                    c.warning
                                                } else {
                                                    c.muted_foreground
                                                })
                                                .child(detail),
                                        )
                                        .when_some(size, |this, size| {
                                            this.child(
                                                div()
                                                    .flex_none()
                                                    .text_color(c.muted_foreground)
                                                    .child(format!("· {size}")),
                                            )
                                        }),
                                ),
                        )
                }))
                .into_any_element(),
        };
        let count = self.selected.len();
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("clean-up.title", cx).child("Clean Up Branches"))
            .child(dialog_description("clean-up.description", cx).child(format!(
                "Local branches merged into {base}, including by squash or rebase, or deleted on the remote. Deleting them here doesn't touch the remote, and ⌘Z brings them back."
            )))
            .child(body)
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("clean-up.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CleanUpEvent::Done))),
                    )
                    .child(
                        Button::new("clean-up.delete")
                            .variant(ButtonVariant::Destructive)
                            .label(match count {
                                0 => "Delete".to_owned(),
                                1 => "Delete 1 Branch".to_owned(),
                                n => format!("Delete {n} Branches"),
                            })
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    ),
            )
    }
}
