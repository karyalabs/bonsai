//! Restore Deleted Files: files a commit deleted, found in history and
//! written back to the working tree as new files.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use bonsai_git::DeletedFile;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use crate::{
    activity_panel::ago,
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

/// Rows shown at once; the filter narrows the rest.
const SHOWN: usize = 200;

pub enum RestoreDeletedEvent {
    /// Restoring started, or the user dismissed the dialog.
    Done,
}

enum Status {
    Loading,
    Ready(Vec<DeletedFile>),
    Failed(SharedString),
}

pub struct RestoreDeletedDialog {
    model: Entity<RepositoryModel>,
    filter: Entity<InputState>,
    status: Status,
    selected: BTreeSet<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RestoreDeletedEvent> for RestoreDeletedDialog {}

/// Whether `file` matches every word of `query`, in its path or the
/// deleting commit's summary, ignoring case.
#[must_use]
pub fn matches_filter(file: &DeletedFile, query: &str) -> bool {
    let haystack = format!("{} {}", file.path, file.summary).to_lowercase();
    query
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
}

impl RestoreDeletedDialog {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name or commit"));
        let subscriptions = vec![cx.subscribe_in(&filter, window, |_, _, event, _, cx| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        })];
        filter.update(cx, |filter, cx| filter.focus(window, cx));
        let mut this = Self {
            model,
            filter,
            status: Status::Loading,
            selected: BTreeSet::new(),
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.deleted_files() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(files) => Status::Ready(files),
                    Err(error) => Status::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn files(&self) -> &[DeletedFile] {
        match &self.status {
            Status::Ready(files) => files,
            _ => &[],
        }
    }

    /// The files matching the filter, newest deletion first.
    #[must_use]
    pub fn visible(&self, cx: &gpui_kit::App) -> Vec<&DeletedFile> {
        let query = self.filter.read(cx).value().to_string();
        self.files()
            .iter()
            .filter(|file| matches_filter(file, &query))
            .collect()
    }

    #[must_use]
    pub fn selected(&self) -> &BTreeSet<String> {
        &self.selected
    }

    pub fn toggle(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.selected.remove(path) {
            self.selected.insert(path.to_owned());
        }
        cx.notify();
    }

    /// Writes the ticked files back as they were before their deletion.
    pub fn restore(&mut self, cx: &mut Context<Self>) {
        let files: Vec<DeletedFile> = self
            .files()
            .iter()
            .filter(|file| self.selected.contains(&file.path))
            .cloned()
            .collect();
        if files.is_empty() {
            return;
        }
        let name = match files.as_slice() {
            [one] => format!("Restore {}", one.path),
            many => format!("Restore {} deleted files", many.len()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    files
                        .iter()
                        .try_for_each(|file| repository.restore_deleted(file))
                },
                cx,
            );
        });
        cx.emit(RestoreDeletedEvent::Done);
    }
}

fn when(time: i64) -> String {
    u64::try_from(time)
        .map(|secs| ago(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)))
        .unwrap_or_default()
}

impl Render for RestoreDeletedDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let body =
            match &self.status {
                Status::Loading => div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Searching history…")
                    .into_any_element(),
                Status::Failed(error) => div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element(),
                Status::Ready(files) if files.is_empty() => div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No deleted files. Every file in this branch's history is still here.")
                    .into_any_element(),
                Status::Ready(_) => {
                    let visible = self.visible(cx);
                    if visible.is_empty() {
                        div()
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child("No deleted files match the filter.")
                            .into_any_element()
                    } else {
                        let more = visible.len().saturating_sub(SHOWN);
                        div()
                            .id("restore-deleted.list")
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .children(visible.into_iter().take(SHOWN).enumerate().map(
                                |(i, file)| {
                                    let path = file.path.clone();
                                    let checked = self.selected.contains(&path);
                                    let detail = format!(
                                        "Deleted {} by {} in {} · {}",
                                        when(file.time),
                                        file.author,
                                        file.oid.short(),
                                        file.summary
                                    );
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.))
                                        .py(px(6.))
                                        .child(
                                            Checkbox::new(("restore-deleted.file", i))
                                                .checked(checked)
                                                .aria_label(SharedString::from(path.clone()))
                                                .on_change(cx.listener(
                                                    move |this, _: &bool, _, cx| {
                                                        this.toggle(&path, cx);
                                                    },
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .truncate()
                                                        .child(file.path.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .truncate()
                                                        .text_color(c.muted_foreground)
                                                        .child(detail),
                                                ),
                                        )
                                },
                            ))
                            .when(more > 0, |list| {
                                list.child(
                                    div()
                                        .py(px(6.))
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(format!("{more} more; filter to find them.")),
                                )
                            })
                            .into_any_element()
                    }
                }
            };
        let count = self.selected.len();
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("restore-deleted.title", cx).child("Restore Deleted Files"))
            .child(dialog_description("restore-deleted.description", cx).child(
                "Files deleted in this branch's history. Restoring writes a file back as it was just before it was deleted, as a new change to commit.",
            ))
            .child(Input::new(&self.filter).aria_label("Filter deleted files"))
            .child(body)
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("restore-deleted.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(RestoreDeletedEvent::Done)),
                            ),
                    )
                    .child(
                        Button::new("restore-deleted.restore")
                            .label(match count {
                                0 => "Restore".to_owned(),
                                1 => "Restore 1 File".to_owned(),
                                n => format!("Restore {n} Files"),
                            })
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.restore(cx))),
                    ),
            )
    }
}
