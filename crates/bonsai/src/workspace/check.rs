//! Check for Damage: `git fsck` over the whole object store, to find
//! missing or corrupt objects.

use bonsai_git::{CancelToken, ObjectCheck};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    repository::RepositoryModel,
    ui::{
        CodeText as _,
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

pub enum CheckEvent {
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Checking,
    Checked(ObjectCheck),
    Failed(SharedString),
}

pub struct CheckDialog {
    model: Entity<RepositoryModel>,
    status: CheckStatus,
    /// Stops the running check when the dialog closes.
    cancel: CancelToken,
}

impl Drop for CheckDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl EventEmitter<CheckEvent> for CheckDialog {}

impl CheckDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            model,
            status: CheckStatus::Checking,
            cancel: CancelToken::new(),
        };
        this.check(cx);
        this
    }

    #[must_use]
    pub fn status(&self) -> &CheckStatus {
        &self.status
    }

    /// Checks the repository again, as after fetching what was missing.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        self.status = CheckStatus::Checking;
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        let cancel = self.cancel.clone();
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.check_objects(Some(cancel)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(check) => CheckStatus::Checked(check),
                    Err(error) => CheckStatus::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for CheckDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let lines = |id: &'static str, lines: &[String], more: usize| {
            div()
                .id(id)
                .flex()
                .flex_col()
                .max_h(px(180.))
                .overflow_y_scroll()
                .px(px(8.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(c.muted)
                .code_font(&theme.fonts.mono)
                .text_xs()
                .children(lines.iter().map(|line| div().child(line.clone())))
                .when(more > 0, |this| this.child(format!("…and {more} more")))
        };
        let body = match &self.status {
            CheckStatus::Checking => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading every object… In a large repository this takes a while."),
            CheckStatus::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone()),
            CheckStatus::Checked(check) => {
                let damaged = !check.problems.is_empty();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(!damaged && check.malformed.is_empty(), |this| {
                        this.child(div().text_sm().text_color(c.success).child(
                            "No damage found. Every object Git has here is readable and nothing it points to is missing.",
                        ))
                    })
                    .when(damaged, |this| {
                        this.child(div().text_sm().text_color(c.destructive).child(format!(
                            "Git found {}.",
                            plural(check.problems.len() + check.more, "problem", "problems")
                        )))
                        .child(lines("check.problems", &check.problems, check.more))
                        .child(div().text_sm().text_color(c.muted_foreground).child(
                            "Fetching won't bring back objects Git believes it already has. If they were pushed, clone the repository afresh and bring over any work you haven't pushed. Until then, don't optimize: that can drop what's left.",
                        ))
                    })
                    .when(!check.malformed.is_empty(), |this| {
                        this.child(div().text_sm().text_color(c.muted_foreground).child(format!(
                            "{} intact but break a format rule, usually from the tool that made them. They're part of the history, so every clone has them, and Git still works with them:",
                            plural(check.malformed.len(), "object is", "objects are")
                        )))
                        .child(lines("check.malformed", &check.malformed, 0))
                    })
                    .when(!check.warnings.is_empty(), |this| {
                        this.child(div().text_sm().text_color(c.muted_foreground).child(format!(
                            "Git also noticed {} it tolerates:",
                            plural(check.warnings.len(), "oddity", "oddities")
                        )))
                        .child(lines("check.warnings", &check.warnings, 0))
                    })
            }
        };
        let checking = matches!(self.status, CheckStatus::Checking);
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("check.title", cx).child("Check for Damage"))
            .child(dialog_description("check.description", cx).child(
                "Reads every object and follows every link with git fsck, to find what a disk error or an interrupted copy may have lost. Nothing is changed.",
            ))
            .child(body)
            .child(
                dialog_footer(cx)
                    .when(!checking, |this| {
                        this.child(
                            Button::new("check.again")
                                .variant(ButtonVariant::Outline)
                                .label("Check Again")
                                .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                        )
                    })
                    .child(
                        Button::new("check.close")
                            .label(if checking { "Cancel" } else { "Done" })
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CheckEvent::Done))),
                    ),
            )
    }
}

/// "1 problem", "3 problems".
fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}
