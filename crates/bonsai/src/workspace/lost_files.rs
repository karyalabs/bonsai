//! Recover Lost Files: file contents that were staged, or saved by a
//! discard, but never committed, which a reset or checkout left behind.
//! Each can be saved to a new file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bonsai_git::{CancelToken, LostFile, LostFiles};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use crate::{
    activity_panel::ago,
    files::byte_size,
    repository::RepositoryModel,
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

/// Rows shown at once; the filter narrows the rest.
const SHOWN: usize = 100;

pub enum LostFilesEvent {
    /// The user dismissed the dialog.
    Done,
}

enum Status {
    Loading,
    Ready(LostFiles),
    Failed(SharedString),
}

/// What happened to a file the user saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    Saving,
    To(PathBuf),
    Failed(SharedString),
}

pub struct LostFilesDialog {
    model: Entity<RepositoryModel>,
    filter: Entity<InputState>,
    status: Status,
    saved: HashMap<String, Saved>,
    cancel: CancelToken,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LostFilesEvent> for LostFilesDialog {}

impl Drop for LostFilesDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Whether `file` matches every word of `query`, in its name or first
/// lines, ignoring case.
#[must_use]
pub fn matches_lost_filter(file: &LostFile, query: &str) -> bool {
    let haystack = format!(
        "{} {}",
        file.name.as_deref().unwrap_or_default(),
        file.preview.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    query
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
}

/// An extension for an unnamed file, from how its text starts.
fn guessed_extension(file: &LostFile) -> &'static str {
    let start = file.preview.as_deref().unwrap_or_default().trim_start();
    if file.binary {
        "bin"
    } else if start.starts_with('{') {
        "json"
    } else if start.starts_with("<?xml") {
        "xml"
    } else if start.to_lowercase().starts_with("<!doctype html") || start.starts_with("<html") {
        "html"
    } else if start.starts_with("#!") {
        "sh"
    } else {
        "txt"
    }
}

/// The name Save As suggests: the file's own, or one from its id.
#[must_use]
pub fn suggested_name(file: &LostFile) -> String {
    file.name
        .as_deref()
        .and_then(|name| Path::new(name).file_name())
        .map_or_else(
            || format!("lost-{}.{}", file.oid.short(), guessed_extension(file)),
            |name| name.to_string_lossy().into_owned(),
        )
}

impl LostFilesDialog {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name or first lines"));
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
            saved: HashMap::new(),
            cancel: CancelToken::new(),
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let cancel = self.cancel.clone();
        let task = cx.background_spawn(async move { repository.lost_files(Some(&cancel)) });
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
    pub fn files(&self) -> &[LostFile] {
        match &self.status {
            Status::Ready(found) => &found.files,
            _ => &[],
        }
    }

    /// The files matching the filter, newest first.
    #[must_use]
    pub fn visible(&self, cx: &gpui_kit::App) -> Vec<&LostFile> {
        let query = self.filter.read(cx).value().to_string();
        self.files()
            .iter()
            .filter(|file| matches_lost_filter(file, &query))
            .collect()
    }

    /// What happened to `file` once saved.
    #[must_use]
    pub fn saved(&self, file: &LostFile) -> Option<&Saved> {
        self.saved.get(file.oid.as_str())
    }

    /// Writes `file`'s contents to `destination`, which the user chose,
    /// and keeps the dialog open for the rest.
    pub fn save_to(&mut self, file: &LostFile, destination: PathBuf, cx: &mut Context<Self>) {
        let key = file.oid.as_str().to_owned();
        self.saved.insert(key.clone(), Saved::Saving);
        cx.notify();
        let repository = self.model.read(cx).repository().clone();
        let oid = file.oid.clone();
        let name = file.name.clone();
        let task = cx.background_spawn(async move {
            repository
                .save_lost_file(&oid, name.as_deref(), &destination)
                .map(|()| destination)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.saved.insert(
                    key,
                    match result {
                        Ok(path) => Saved::To(path),
                        Err(error) => Saved::Failed(error.to_string().into()),
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn save_as(&mut self, file: LostFile, cx: &mut Context<Self>) {
        let root = self.model.read(cx).repository().root().to_path_buf();
        let path = cx.prompt_for_new_path(&root, Some(&suggested_name(&file)));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.save_to(&file, path, cx));
        })
        .detach();
    }
}

fn lost_when(file: &LostFile) -> String {
    file.time
        .and_then(|secs| u64::try_from(secs).ok())
        .map_or_else(
            || "Stored before Git last packed objects".to_owned(),
            |secs| {
                format!(
                    "Stored {}",
                    ago(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                )
            },
        )
}

impl Render for LostFilesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let muted = |text: &'static str| {
            div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let body = match &self.status {
            Status::Loading => muted("Searching the object store…"),
            Status::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Status::Ready(found) if found.files.is_empty() => {
                muted("No lost files found. Git may already have cleaned up older ones.")
            }
            Status::Ready(found) => {
                let unlisted = found.total.saturating_sub(found.files.len());
                let visible = self.visible(cx);
                if visible.is_empty() {
                    muted("No lost files match the filter.")
                } else {
                    let more = visible.len().saturating_sub(SHOWN);
                    let rows: Vec<LostFile> = visible.into_iter().take(SHOWN).cloned().collect();
                    div()
                        .id("lost-files.list")
                        .max_h(px(380.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(rows.into_iter().enumerate().map(|(i, file)| {
                            let title = file
                                .name
                                .clone()
                                .unwrap_or_else(|| "Unnamed file".to_owned());
                            let mut detail =
                                format!("{} · {}", lost_when(&file), byte_size(file.size));
                            if file.binary {
                                detail.push_str(" · Binary");
                            }
                            if file.from_commit {
                                detail.push_str(" · From a lost commit");
                            }
                            let saved = self.saved(&file).cloned();
                            let preview = file.preview.clone().filter(|p| !p.trim().is_empty());
                            let label = SharedString::from(format!(
                                "Save {title} ({}) As",
                                file.oid.short()
                            ));
                            div()
                                .flex()
                                .items_start()
                                .gap(px(10.))
                                .py(px(8.))
                                .border_b_1()
                                .border_color(c.border)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(div().text_sm().truncate().child(title))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(c.muted_foreground)
                                                .child(detail),
                                        )
                                        .when_some(saved, |column, saved| {
                                            let (text, color) = match saved {
                                                Saved::Saving => {
                                                    ("Saving…".to_owned(), c.muted_foreground)
                                                }
                                                Saved::To(path) => (
                                                    format!("Saved to {}", path.display()),
                                                    c.success,
                                                ),
                                                Saved::Failed(error) => {
                                                    (error.to_string(), c.destructive)
                                                }
                                            };
                                            column.child(
                                                div().text_xs().text_color(color).child(text),
                                            )
                                        })
                                        .when_some(preview, |column, preview| {
                                            column.child(
                                                div()
                                                    .mt(px(4.))
                                                    .px(px(8.))
                                                    .py(px(6.))
                                                    .rounded(px(4.))
                                                    .bg(c.muted)
                                                    .text_xs()
                                                    .code_font(&theme.fonts.mono)
                                                    .text_color(c.muted_foreground)
                                                    .max_h(px(64.))
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .children(preview.lines().take(4).map(
                                                        |line| {
                                                            div().truncate().child(line.to_owned())
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                                .child(
                                    Button::new(("lost-files.save", i))
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .label("Save As…")
                                        .aria_label(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.save_as(file.clone(), cx);
                                        })),
                                )
                        }))
                        .when(more > 0, |list| {
                            list.child(
                                div()
                                    .py(px(6.))
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(format!("{more} more; filter to find them.")),
                            )
                        })
                        .when(unlisted > 0, |list| {
                            list.child(
                                div()
                                    .py(px(6.))
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(format!(
                                        "Showing the newest {}; {unlisted} older {} listed.",
                                        found.files.len(),
                                        if unlisted == 1 {
                                            "one isn't"
                                        } else {
                                            "ones aren't"
                                        }
                                    )),
                            )
                        })
                        .into_any_element()
                }
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("lost-files.title", cx).child("Recover Lost Files"))
            .child(dialog_description("lost-files.description", cx).child(
                "Files that are in no branch, stash or the index any more: changes staged and then reset or checked out, files Bonsai backed up when you discarded them, and files of commits nothing points to. Git keeps them for at least two weeks, until it next cleans up; Optimize Repository with pruning removes them at once. Saving one writes it to a file and changes nothing in the repository.",
            ))
            .child(Input::new(&self.filter).aria_label("Filter lost files"))
            .child(body)
            .child(
                dialog_footer(cx).child(
                    Button::new("lost-files.close")
                        .variant(ButtonVariant::Outline)
                        .label("Close")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(LostFilesEvent::Done))),
                ),
            )
    }
}
