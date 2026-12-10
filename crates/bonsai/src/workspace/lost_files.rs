//! Recover Lost Files: file contents that were staged, or saved by a
//! discard, but never committed, which a reset or checkout left behind.
//! Each can be saved to a new file.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bonsai_git::{CancelToken, LostFile};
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
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

/// Rows shown at once; the filter narrows the rest.
const SHOWN: usize = 100;

pub enum LostFilesEvent {
    /// The user saved a file or dismissed the dialog.
    Done,
}

enum Status {
    Loading,
    Ready(Vec<LostFile>),
    Failed(SharedString),
}

pub struct LostFilesDialog {
    model: Entity<RepositoryModel>,
    filter: Entity<InputState>,
    status: Status,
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

/// The name Save As suggests: the file's own, or one from its id.
#[must_use]
pub fn suggested_name(file: &LostFile) -> String {
    file.name
        .as_deref()
        .and_then(|name| Path::new(name).file_name())
        .map_or_else(
            || {
                let extension = if file.binary { "bin" } else { "txt" };
                format!("lost-{}.{extension}", file.oid.short())
            },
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
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name or content"));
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
            Status::Ready(files) => files,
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

    /// Writes `file`'s contents to `destination`, a new file, and closes.
    pub fn save_to(&mut self, file: &LostFile, destination: PathBuf, cx: &mut Context<Self>) {
        let oid = file.oid.clone();
        let name = format!(
            "Save Lost File as {}",
            destination
                .file_name()
                .map_or_else(|| "a file".into(), |n| n.to_string_lossy())
        );
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                name,
                move |repository| repository.save_lost_file(&oid, &destination),
                cx,
            );
        });
        cx.emit(LostFilesEvent::Done);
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
            || "Lost before Git last packed objects".to_owned(),
            |secs| {
                format!(
                    "Lost {}",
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
            Status::Ready(files) if files.is_empty() => {
                muted("No lost files. Everything you staged is in a commit, a stash or the index.")
            }
            Status::Ready(_) => {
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
                            let preview = file.preview.clone().filter(|p| !p.trim().is_empty());
                            let label = SharedString::from(format!("Save {title} As"));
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
                                        .when_some(preview, |column, preview| {
                                            column.child(
                                                div()
                                                    .mt(px(4.))
                                                    .px(px(8.))
                                                    .py(px(6.))
                                                    .rounded(px(4.))
                                                    .bg(c.muted)
                                                    .text_xs()
                                                    .font_family(theme.fonts.mono.clone())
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
                "Contents you staged but never committed, left behind by a reset, a discard or a checkout. Git keeps them until it next cleans up, usually for two weeks. Saving one writes it to a new file and changes nothing in the repository. Lost commits and dropped stashes are in Recover Lost Commits.",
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
