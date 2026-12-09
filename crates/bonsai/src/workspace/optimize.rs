//! Optimize Repository: how much room the repository's objects take, and
//! packing them tighter with `git gc`.

use bonsai_git::StorageStats;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    files::byte_size,
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

/// The operation's name, which the dialog watches for.
pub const OPTIMIZE: &str = "Optimize repository";

pub enum OptimizeEvent {
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptimizeStatus {
    Measuring,
    Ready(StorageStats),
    Optimizing(StorageStats),
    /// Before and after.
    Finished(StorageStats, StorageStats),
    Failed(SharedString),
}

pub struct OptimizeDialog {
    model: Entity<RepositoryModel>,
    status: OptimizeStatus,
    thorough: bool,
    _events: Subscription,
}

impl EventEmitter<OptimizeEvent> for OptimizeDialog {}

impl OptimizeDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            if let RepositoryEvent::OperationFinished { name, error, .. } = event
                && name.as_ref() == OPTIMIZE
            {
                match error {
                    Some(error) => {
                        this.status = OptimizeStatus::Failed(error.clone());
                        cx.notify();
                    }
                    None => this.measure(cx),
                }
            }
        });
        let mut this = Self {
            model,
            status: OptimizeStatus::Measuring,
            thorough: false,
            _events: events,
        };
        this.measure(cx);
        this
    }

    #[must_use]
    pub fn status(&self) -> &OptimizeStatus {
        &self.status
    }

    pub fn set_thorough(&mut self, thorough: bool, cx: &mut Context<Self>) {
        self.thorough = thorough;
        cx.notify();
    }

    fn measure(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.storage_stats() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match (result, &this.status) {
                    (Err(error), _) => OptimizeStatus::Failed(error.to_string().into()),
                    (Ok(after), OptimizeStatus::Optimizing(before)) => {
                        OptimizeStatus::Finished(*before, after)
                    }
                    (Ok(stats), _) => OptimizeStatus::Ready(stats),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Packs the repository with `git gc`, then measures it again.
    pub fn optimize(&mut self, cx: &mut Context<Self>) {
        let OptimizeStatus::Ready(before) = self.status else {
            return;
        };
        self.status = OptimizeStatus::Optimizing(before);
        let thorough = self.thorough;
        self.model.update(cx, |model, cx| {
            model.run(
                OPTIMIZE,
                move |repository| repository.optimize(thorough),
                cx,
            );
        });
        cx.notify();
    }
}

/// Whether Git has the changed-path index that speeds up file history.
fn index_line(stats: &StorageStats) -> String {
    match stats.path_index {
        bonsai_git::PathIndex::Built => "Built".to_owned(),
        bonsai_git::PathIndex::Missing => "Not built yet".to_owned(),
        bonsai_git::PathIndex::Unavailable => "Not kept for this repository".to_owned(),
    }
}

/// "3021 objects in 3 packs, 12 loose", or "341 loose objects".
fn objects_line(stats: &StorageStats) -> String {
    let loose = stats.loose_objects;
    let packs = match stats.packs {
        0 => return format!("{loose} loose objects"),
        1 => "1 pack".to_owned(),
        n => format!("{n} packs"),
    };
    let loose = if loose == 0 {
        String::new()
    } else {
        format!(", {loose} loose")
    };
    format!("{} objects in {packs}{loose}", stats.packed_objects)
}

impl Render for OptimizeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let stat = |label: &str, value: String| {
            div()
                .flex()
                .justify_between()
                .text_sm()
                .child(div().text_color(c.muted_foreground).child(label.to_owned()))
                .child(value)
        };
        let body = match &self.status {
            OptimizeStatus::Measuring => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Measuring…"),
            OptimizeStatus::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone()),
            OptimizeStatus::Ready(stats) | OptimizeStatus::Optimizing(stats) => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(stat("Size", byte_size(stats.total_bytes())))
                .child(stat("Objects", objects_line(stats)))
                .child(stat("File history index", index_line(stats)))
                .when(
                    matches!(self.status, OptimizeStatus::Ready(_)) && !stats.worth_optimizing(),
                    |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child("Already packed. A thorough pass may still save a little."),
                        )
                    },
                ),
            OptimizeStatus::Finished(before, after) => {
                let saved = before.total_bytes().saturating_sub(after.total_bytes());
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(stat(
                        "Size",
                        format!(
                            "{} → {}",
                            byte_size(before.total_bytes()),
                            byte_size(after.total_bytes())
                        ),
                    ))
                    .child(stat("Objects", objects_line(after)))
                    .child(stat("File history index", index_line(after)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if saved > 0 {
                                c.success
                            } else {
                                c.muted_foreground
                            })
                            .child(if saved > 0 {
                                format!("Saved {}.", byte_size(saved))
                            } else {
                                "It was already as small as it gets.".to_owned()
                            }),
                    )
            }
        };
        let ready = matches!(self.status, OptimizeStatus::Ready(_));
        let optimizing = matches!(self.status, OptimizeStatus::Optimizing(_));
        let finished = matches!(
            self.status,
            OptimizeStatus::Finished(..) | OptimizeStatus::Failed(_)
        );
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("optimize.title", cx).child("Optimize Repository"))
            .child(dialog_description("optimize.description", cx).child(
                "Packs loose objects together and drops ones nothing refers to any more, with git gc, then indexes which files each commit changed, so file history and blame are faster. Your branches, stashes and history stay as they are.",
            ))
            .child(body)
            .when(!finished, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_sm()
                        .child(
                            Checkbox::new("optimize.thorough")
                                .checked(self.thorough)
                                .disabled(optimizing)
                                .aria_label("Thorough")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.set_thorough(*checked, cx);
                                })),
                        )
                        .child("Thorough (much slower, a little smaller)"),
                )
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("optimize.close")
                            .variant(if finished {
                                ButtonVariant::Default
                            } else {
                                ButtonVariant::Outline
                            })
                            .label(if finished { "Done" } else { "Cancel" })
                            .disabled(optimizing)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OptimizeEvent::Done))),
                    )
                    .when(!finished, |this| {
                        this.child(
                            Button::new("optimize.run")
                                .label(if optimizing { "Optimizing…" } else { "Optimize" })
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, _, cx| this.optimize(cx))),
                        )
                    }),
            )
    }
}
