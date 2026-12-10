//! Readable Diffs: show binary property lists, `.strings` files,
//! documents and SQLite databases as text in diffs, with tools that come
//! with macOS. Set up for this clone only.

use bonsai_git::ReadableState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Window, div, px,
};

use crate::{
    diff_pane::READABLE_OPERATION,
    repository::{RepositoryEvent, RepositoryModel},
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
    /// The kind being turned on or off.
    busy: Option<&'static str>,
    _subscription: Subscription,
}

impl EventEmitter<ReadableDiffsEvent> for ReadableDiffsDialog {}

/// What a kind's row says under its name.
fn caption(state: &ReadableState) -> String {
    let kind = state.kind;
    if !state.available {
        return format!(
            "Needs {}, which isn't on this Mac.{}",
            kind.tool,
            if state.on {
                " Binary files of this kind show a checksum until it is."
            } else {
                ""
            }
        );
    }
    let mut parts = vec![
        kind.shows.to_owned(),
        format!("Files named {}.", kind.patterns.join(", ")),
        match state.files {
            0 => "None here yet.".to_owned(),
            1 => "1 here.".to_owned(),
            n => format!("{n} here."),
        },
    ];
    if state.set_by_repository > 0 {
        parts.push(format!(
            "The repository already sets how {} diffed; this overrides that.",
            if state.set_by_repository == 1 {
                "1 of them is".to_owned()
            } else {
                format!("{} of them are", state.set_by_repository)
            }
        ));
    }
    if state.in_lfs > 0 {
        parts.push(format!(
            "{} in Git LFS, so a diff downloads {} first.",
            if state.in_lfs == 1 {
                "1 is".to_owned()
            } else {
                format!("{} are", state.in_lfs)
            },
            if state.in_lfs == 1 { "it" } else { "them" }
        ));
    }
    parts.join(" ")
}

impl ReadableDiffsDialog {
    pub fn new(model: Entity<RepositoryModel>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            if let RepositoryEvent::OperationFinished { name, error, .. } = event
                && name.starts_with(READABLE_OPERATION)
            {
                this.busy = None;
                this.error.clone_from(error);
                this.load(cx);
            }
        });
        let mut this = Self {
            model,
            states: None,
            error: None,
            busy: None,
            _subscription: subscription,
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

    /// Turns `id` on or off. Every diff reloads once it's done.
    pub fn set(&mut self, id: &'static str, on: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(kind) = bonsai_git::READABLE_KINDS.iter().find(|kind| kind.id == id) else {
            return;
        };
        self.busy = Some(id);
        self.error = None;
        let name = format!(
            "{READABLE_OPERATION}show {} {}",
            kind.name.to_lowercase(),
            if on { "as text" } else { "as stored" }
        );
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                name,
                move |repository| repository.set_readable_diff(id, on),
                cx,
            );
        });
        cx.notify();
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
                    SettingsSheet::row(
                        kind.name,
                        caption(state),
                        None,
                        Switch::new(SharedString::from(format!("readable-diffs.{}", kind.id)))
                            .aria_label(kind.name)
                            .checked(state.on)
                            .disabled((!state.available && !state.on) || self.busy.is_some())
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
                "Show these kinds of file as text in diffs, converted by tools that come with macOS, instead of \u{201c}binary file\u{201d}. This is set up for this copy of the repository only: nothing is committed, and teammates aren't affected. Files of these kinds that are already text show as they are; converted ones can be read but not staged line by line.",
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
