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

/// At most this many tracked-but-ignored files are listed; Select All
/// takes the rest too.
const TRACKED_SHOWN: usize = 500;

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
    /// Tracked files the ignore rules match, which Git keeps tracking.
    tracked: Vec<String>,
    /// Those ticked to stop tracking.
    untrack: BTreeSet<String>,
}

impl EventEmitter<RemoveIgnoredEvent> for RemoveIgnoredDialog {}

impl RemoveIgnoredDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            model,
            status: Status::Loading,
            selected: BTreeSet::new(),
            sources: HashMap::new(),
            tracked: Vec::new(),
            untrack: BTreeSet::new(),
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            let entries = repository.ignored_entries()?;
            let tracked = repository.tracked_ignored().unwrap_or_default();
            let mut paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
            paths.extend(tracked.iter().cloned());
            // Where each rule is matters less than the list itself.
            let sources: HashMap<String, IgnoreSource> = repository
                .ignore_sources(&paths)
                .unwrap_or_default()
                .into_iter()
                .zip(paths)
                .filter_map(|(source, path)| Some((path, source?)))
                .collect();
            Ok::<_, bonsai_git::Error>((entries, sources, tracked))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok((entries, sources, tracked)) => {
                        this.sources = sources;
                        // Some are tracked on purpose, such as an example
                        // settings file: none start ticked.
                        this.untrack = BTreeSet::new();
                        this.tracked = tracked;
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

    #[must_use]
    pub fn tracked(&self) -> &[String] {
        &self.tracked
    }

    pub fn toggle_untrack(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.untrack.remove(path) {
            self.untrack.insert(path.to_owned());
        }
        cx.notify();
    }

    /// Ticks every tracked-but-ignored file, or none when all are ticked.
    pub fn toggle_all_untrack(&mut self, cx: &mut Context<Self>) {
        self.untrack = if self.untrack.len() == self.tracked.len() {
            BTreeSet::new()
        } else {
            self.tracked.iter().cloned().collect()
        };
        cx.notify();
    }

    /// Stops tracking the ticked tracked-but-ignored files, keeping them
    /// on disk; the removal is staged for the next commit.
    pub fn stop_tracking(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<std::path::PathBuf> = self.untrack.iter().map(Into::into).collect();
        if paths.is_empty() {
            return;
        }
        let name = match paths.as_slice() {
            [one] => format!("Stop tracking {}", one.display()),
            many => format!("Stop tracking {} ignored files", many.len()),
        };
        self.model.update(cx, |model, cx| {
            model.run(name, move |repository| repository.untrack(&paths), cx);
        });
        cx.emit(RemoveIgnoredEvent::Done);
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
                .child("Nothing to remove. No untracked files are ignored.")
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
        let tracked = (!self.tracked.is_empty()).then(|| {
            let untrack = self.untrack.len();
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .bg(c.muted.opacity(0.4))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(match self.tracked.len() {
                            1 => "1 tracked file matches your ignore rules".to_owned(),
                            n => format!("{n} tracked files match your ignore rules"),
                        }),
                )
                .child(div().text_xs().text_color(c.muted_foreground).child(
                    "Git keeps tracking a file that was added before it was ignored, or added on purpose. Stopping keeps your copy, but your next commit removes it from the repository, so it's deleted for others when they pull.",
                ))
                .child(
                    div()
                        .id("remove-ignored.tracked")
                        .max_h(px(140.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(self.tracked.iter().take(TRACKED_SHOWN).enumerate().map(|(i, path)| {
                            let toggle = path.clone();
                            let rule = self.sources.get(path).map(IgnoreSource::describe);
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .py(px(3.))
                                .child(
                                    Checkbox::new(("remove-ignored.tracked-entry", i))
                                        .checked(self.untrack.contains(path))
                                        .aria_label(SharedString::from(path.clone()))
                                        .on_change(cx.listener(move |this, _: &bool, _, cx| {
                                            this.toggle_untrack(&toggle, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().text_sm().truncate().child(path.clone()))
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
                        })),
                )
                .when(self.tracked.len() > TRACKED_SHOWN, |this| {
                    this.child(div().text_xs().text_color(c.muted_foreground).child(format!(
                        "And {} more not shown. Select All includes them.",
                        self.tracked.len() - TRACKED_SHOWN
                    )))
                })
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(
                            Button::new("remove-ignored.tracked-all")
                                .variant(ButtonVariant::Ghost)
                                .label(if untrack == self.tracked.len() {
                                    "Select None"
                                } else {
                                    "Select All"
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_all_untrack(cx))),
                        )
                        .child(
                        Button::new("remove-ignored.stop-tracking")
                            .variant(ButtonVariant::Outline)
                            .label(match untrack {
                                0 => "Stop Tracking".to_owned(),
                                1 => "Stop Tracking 1 File".to_owned(),
                                n => format!("Stop Tracking {n} Files"),
                            })
                            .disabled(untrack == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.stop_tracking(cx))),
                        ),
                )
        });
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
            .when_some(tracked, gpui_kit::ParentElement::child)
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
