//! Remove Ignored Files: what `.gitignore` keeps out of Git (build output,
//! caches, dependencies), listed with sizes and deleted on request.

use std::collections::{BTreeSet, HashMap};

use bonsai_git::{IgnoreSource, IgnoredEntry};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    releases_view::file_size,
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

pub enum RemoveIgnoredEvent {
    /// Removing started, or the user dismissed the dialog.
    Done,
}

enum Status {
    Loading,
    Ready(Vec<IgnoredEntry>),
    Failed(SharedString),
}

pub struct RemoveIgnoredDialog {
    model: Entity<RepositoryModel>,
    status: Status,
    selected: BTreeSet<String>,
    /// The rule that ignores each entry, by path, where Git could tell.
    sources: HashMap<String, IgnoreSource>,
}

impl EventEmitter<RemoveIgnoredEvent> for RemoveIgnoredDialog {}

impl RemoveIgnoredDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            model,
            status: Status::Loading,
            selected: BTreeSet::new(),
            sources: HashMap::new(),
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            let entries = repository.ignored_entries()?;
            let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
            // Where each rule is matters less than the list itself.
            let sources: HashMap<String, IgnoreSource> = repository
                .ignore_sources(&paths)
                .unwrap_or_default()
                .into_iter()
                .zip(paths)
                .filter_map(|(source, path)| Some((path, source?)))
                .collect();
            Ok::<_, bonsai_git::Error>((entries, sources))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok((entries, sources)) => {
                        this.sources = sources;
                        // Folders are usually build output or caches that
                        // tools recreate; single files are often local
                        // settings or secrets such as `.env`, so they start
                        // unticked.
                        this.selected = entries
                            .iter()
                            .filter(|e| e.is_dir)
                            .map(|e| e.path.clone())
                            .collect();
                        Status::Ready(entries)
                    }
                    Err(error) => Status::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn entries(&self) -> &[IgnoredEntry] {
        match &self.status {
            Status::Ready(entries) => entries,
            _ => &[],
        }
    }

    #[must_use]
    pub fn selected(&self) -> &BTreeSet<String> {
        &self.selected
    }

    /// The bytes the ticked entries take up.
    #[must_use]
    pub fn selected_bytes(&self) -> u64 {
        self.entries()
            .iter()
            .filter(|e| self.selected.contains(&e.path))
            .map(|e| e.bytes)
            .sum()
    }

    pub fn toggle(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.selected.remove(path) {
            self.selected.insert(path.to_owned());
        }
        cx.notify();
    }

    /// Ticks every entry, or none when all are ticked.
    pub fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let all: BTreeSet<String> = self.entries().iter().map(|e| e.path.clone()).collect();
        self.selected = if self.selected == all {
            BTreeSet::new()
        } else {
            all
        };
        cx.notify();
    }

    /// Deletes the ticked entries.
    pub fn remove(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<String> = self.selected.iter().cloned().collect();
        if paths.is_empty() {
            return;
        }
        let name = match paths.as_slice() {
            [one] => format!("Remove {}", one.trim_end_matches('/')),
            many => format!("Remove {} ignored items", many.len()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.remove_ignored(&paths),
                cx,
            );
        });
        cx.emit(RemoveIgnoredEvent::Done);
    }
}

impl Render for RemoveIgnoredDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let body = match &self.status {
            Status::Loading => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Measuring ignored files…")
                .into_any_element(),
            Status::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Status::Ready(entries) if entries.is_empty() => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Nothing to remove. No files in the working tree are ignored.")
                .into_any_element(),
            Status::Ready(entries) => div()
                .id("remove-ignored.list")
                .max_h(px(320.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(entries.iter().enumerate().map(|(i, entry)| {
                    let path = entry.path.clone();
                    let checked = self.selected.contains(&path);
                    let detail = if entry.is_dir {
                        "Folder".to_owned()
                    } else {
                        "File; may hold local settings or secrets".to_owned()
                    };
                    let rule = self.sources.get(&entry.path).map(IgnoreSource::describe);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .py(px(6.))
                        .child(
                            Checkbox::new(("remove-ignored.entry", i))
                                .checked(checked)
                                .aria_label(SharedString::from(path.clone()))
                                .on_change(cx.listener(move |this, _: &bool, _, cx| {
                                    this.toggle(&path, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().truncate().child(entry.path.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if entry.is_dir {
                                            c.muted_foreground
                                        } else {
                                            c.warning
                                        })
                                        .child(detail),
                                )
                                .when_some(rule, |this, rule| {
                                    this.child(
                                        div()
                                            .text_xs()
                                            .text_color(c.muted_foreground)
                                            .truncate()
                                            .child(rule),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(c.muted_foreground)
                                .child(file_size(entry.bytes)),
                        )
                }))
                .into_any_element(),
        };
        let count = self.selected.len();
        let bytes = self.selected_bytes();
        let has_entries = !self.entries().is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("remove-ignored.title", cx).child("Remove Ignored Files"))
            .child(dialog_description("remove-ignored.description", cx).child(
                "Files and folders your .gitignore keeps out of Git, such as build output, caches and dependencies. Tools make them again when needed. Removing them can't be undone.",
            ))
            .child(body)
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("remove-ignored.all")
                            .variant(ButtonVariant::Ghost)
                            .label("Select All")
                            .disabled(!has_entries)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("remove-ignored.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(RemoveIgnoredEvent::Done)),
                            ),
                    )
                    .child(
                        Button::new("remove-ignored.remove")
                            .variant(ButtonVariant::Destructive)
                            .label(if count == 0 {
                                "Remove".to_owned()
                            } else {
                                format!("Remove {}", file_size(bytes))
                            })
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                    ),
            )
    }
}
