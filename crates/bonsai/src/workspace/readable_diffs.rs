//! Readable Diffs: show binary property lists, `.strings` files,
//! documents and SQLite databases as text in diffs, with tools that come
//! with macOS. Set up for this clone only.

use bonsai_git::ReadableState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Window, div, px,
};

use crate::{
    repository::RepositoryModel,
    settings_sheet::SettingsSheet,
    ui::{
        button::Button,
        dialog::{dialog_description, dialog_footer, dialog_title},
        switch::Switch,
        theme::UiTheme,
    },
};

pub enum ReadableDiffsEvent {
    Done,
}

pub struct ReadableDiffsDialog {
    model: Entity<RepositoryModel>,
    states: Option<Result<Vec<ReadableState>, SharedString>>,
    error: Option<SharedString>,
}

impl EventEmitter<ReadableDiffsEvent> for ReadableDiffsDialog {}

/// "12 files here", or none.
fn files_here(count: usize) -> String {
    match count {
        0 => "No such files here yet.".to_owned(),
        1 => "1 file here.".to_owned(),
        n => format!("{n} files here."),
    }
}

impl ReadableDiffsDialog {
    pub fn new(model: Entity<RepositoryModel>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            model,
            states: None,
            error: None,
        };
        this.load(cx);
        this
    }

    #[must_use]
    pub fn states(&self) -> &[ReadableState] {
        match &self.states {
            Some(Ok(states)) => states,
            _ => &[],
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.readable_diffs() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.states = Some(result.map_err(|error| error.to_string().into()));
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set(&mut self, id: &'static str, on: bool, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.set_readable_diff(id, on) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.error = result.err().map(|error| error.to_string().into());
                this.load(cx);
                // Diffs on screen show the change.
                this.model.update(cx, RepositoryModel::refresh);
            });
        })
        .detach();
    }
}

impl Render for ReadableDiffsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let body = match &self.states {
            None => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Checking this repository…")
                .into_any_element(),
            Some(Err(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(states)) => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .children(states.iter().map(|state| {
                    let kind = state.kind;
                    let caption = if state.available || state.on {
                        format!(
                            "{} {} ({})",
                            kind.shows,
                            files_here(state.files),
                            kind.patterns.join(", ")
                        )
                    } else {
                        format!("Needs {}, which isn't on this Mac.", kind.tool)
                    };
                    SettingsSheet::row(
                        kind.name,
                        caption,
                        None,
                        Switch::new(SharedString::from(format!("readable-diffs.{}", kind.id)))
                            .aria_label(kind.name)
                            .checked(state.on)
                            .disabled(!state.available && !state.on)
                            .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                this.set(kind.id, *on, cx);
                            })),
                        &theme,
                    )
                }))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("readable-diffs.title", cx).child("Readable Diffs"))
            .child(dialog_description("readable-diffs.description", cx).child(
                "Show these kinds of file as text in diffs, converted by tools that come with macOS, instead of \u{201c}binary file\u{201d}. This is set up for this copy of the repository only: nothing is committed, and teammates aren't affected. Converted diffs can be read but not staged line by line.",
            ))
            .child(body)
            .when_some(self.error.clone(), |column, error| {
                column.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx).child(
                    Button::new("readable-diffs.done")
                        .label("Done")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ReadableDiffsEvent::Done))),
                ),
            )
    }
}
