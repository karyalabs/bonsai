//! Local History: the snapshots Bonsai keeps of uncommitted work, with
//! the files each changed, a preview, and Restore to put them back in the
//! work tree (undoable).

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bonsai_git::{LocalSnapshot, SnapshotChange, SnapshotFile};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use crate::{
    activity_panel::ago,
    repository::{RepositoryEvent, RepositoryModel, UndoHints, changed_paths},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

const RESTORE: &str = "Restore from local history";

/// Lines of a file's preview.
const PREVIEW_LINES: usize = 40;

pub enum LocalHistoryEvent {
    Done,
}

/// The selected file's text in the snapshot.
enum Preview {
    Nothing,
    Loading,
    /// Deleted in the snapshot, binary or too big.
    Unavailable,
    Text(String),
}

enum Status {
    Loading,
    Ready(Vec<LocalSnapshot>),
    Failed(SharedString),
}

pub struct LocalHistoryDialog {
    model: Entity<RepositoryModel>,
    status: Status,
    enabled: bool,
    selected: usize,
    files: Option<Result<Vec<SnapshotFile>, SharedString>>,
    file: Option<String>,
    preview: Preview,
    /// What the last restore or snapshot did, and whether it failed.
    note: Option<(SharedString, bool)>,
    /// What the running restore says once it's done.
    restoring: Option<SharedString>,
    _subscription: Subscription,
}

impl EventEmitter<LocalHistoryEvent> for LocalHistoryDialog {}

fn seconds_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn when(snapshot: &LocalSnapshot) -> String {
    ago(UNIX_EPOCH + Duration::from_secs(u64::try_from(snapshot.time).unwrap_or_default()))
}

impl LocalHistoryDialog {
    pub fn new(model: Entity<RepositoryModel>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            if let RepositoryEvent::OperationFinished { name, error, .. } = event
                && name.as_ref() == RESTORE
                && let Some(done) = this.restoring.take()
            {
                this.note = Some(match error {
                    None => (done, false),
                    Some(error) => (error.clone(), true),
                });
                cx.notify();
            }
        });
        let mut this = Self {
            model,
            status: Status::Loading,
            enabled: true,
            selected: 0,
            files: None,
            file: None,
            preview: Preview::Nothing,
            note: None,
            restoring: None,
            _subscription: subscription,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            (
                repository.local_snapshots(),
                repository.local_history_enabled(),
            )
        });
        cx.spawn(async move |this, cx| {
            let (result, enabled) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.enabled = enabled;
                this.status = match result {
                    Ok(list) => Status::Ready(list),
                    Err(error) => Status::Failed(error.to_string().into()),
                };
                this.select(0, cx);
            });
        })
        .detach();
    }

    #[must_use]
    pub fn snapshots(&self) -> &[LocalSnapshot] {
        match &self.status {
            Status::Ready(list) => list,
            _ => &[],
        }
    }

    #[must_use]
    pub fn files(&self) -> &[SnapshotFile] {
        match &self.files {
            Some(Ok(files)) => files,
            _ => &[],
        }
    }

    #[must_use]
    pub fn note(&self) -> Option<&SharedString> {
        self.note.as_ref().map(|(text, _)| text)
    }

    fn snapshot(&self) -> Option<LocalSnapshot> {
        self.snapshots().get(self.selected).cloned()
    }

    pub fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.files = None;
        self.file = None;
        self.preview = Preview::Nothing;
        cx.notify();
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.local_snapshot_files(&snapshot) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected != index {
                    return;
                }
                let first = result
                    .as_ref()
                    .ok()
                    .and_then(|files| files.first())
                    .map(|f| f.path.clone());
                this.files = Some(result.map_err(|e| e.to_string().into()));
                if let Some(first) = first {
                    this.show_file(first, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn show_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        self.file = Some(path.clone());
        self.preview = Preview::Loading;
        cx.notify();
        let repository = self.model.read(cx).repository().clone();
        let wanted = path.clone();
        let task = cx.background_spawn(async move {
            repository
                .local_snapshot_text(&snapshot, &wanted)
                .ok()
                .flatten()
        });
        cx.spawn(async move |this, cx| {
            let text = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.file.as_deref() == Some(path.as_str()) {
                    this.preview = text.map_or(Preview::Unavailable, Preview::Text);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Writes `paths` back as the selected snapshot has them, saving the
    /// current versions first so Undo can put them back.
    pub fn restore(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        self.note = Some(("Restoring…".into(), false));
        self.restoring = Some(
            if count == 1 {
                format!("Restored {}. Undo puts the current version back.", paths[0])
            } else {
                format!("Restored {count} files. Undo puts the current versions back.")
            }
            .into(),
        );
        let backup: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        self.model.update(cx, |model, cx| {
            model.run_with(
                RESTORE,
                UndoHints {
                    backup,
                    ..UndoHints::default()
                },
                move |repository| repository.restore_from_snapshot(&snapshot, &paths),
                cx,
            );
        });
        cx.notify();
    }

    /// Takes a snapshot of the work tree now.
    pub fn snapshot_now(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let changed = model.snapshot().map_or_default(changed_paths);
        let repository = model.repository().clone();
        let task =
            cx.background_spawn(
                async move { repository.take_local_snapshot(&changed, seconds_now()) },
            );
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.note = Some(match result {
                    Ok(Some(_)) => ("Snapshot taken.".into(), false),
                    Ok(None) => (
                        "Nothing new to keep: no change since the last snapshot or commit, or only changes Bonsai doesn't keep.".into(),
                        false,
                    ),
                    Err(error) => (error.to_string().into(), true),
                });
                this.load(cx);
            });
        })
        .detach();
    }

    fn set_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.set_local_history_enabled(on) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.note = Some((error.to_string().into(), true));
                } else {
                    this.note = None;
                }
                this.load(cx);
            });
        })
        .detach();
    }

    fn render_list(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        div()
            .id("local-history.snapshots")
            .w(px(230.))
            .flex_none()
            .h(px(360.))
            .overflow_y_scroll()
            .border_r_1()
            .border_color(c.border)
            .pr(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(self.snapshots().iter().enumerate().map(|(i, snapshot)| {
                let selected = i == self.selected;
                let detail = snapshot
                    .branch
                    .clone()
                    .unwrap_or_else(|| "Detached HEAD".to_owned());
                div()
                    .id(("local-history.snapshot", i))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(c.accent))
                    .when(!selected, |row| row.hover(|row| row.bg(c.muted)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
                    .child(div().text_sm().child(when(snapshot)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .truncate()
                            .child(detail),
                    )
            }))
            .into_any_element()
    }

    fn render_files(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let muted = |text: String| {
            div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let files = match &self.files {
            None => return muted("Reading the snapshot…".to_owned()),
            Some(Err(error)) => return muted(error.to_string()),
            Some(Ok(files)) => files.clone(),
        };
        let skipped = self.snapshot().map_or_default(|s| s.skipped);
        let changed = files.len();
        // Restore All brings back changed and added files; a deleted one,
        // or one too big to keep, has its own row.
        let all: Vec<String> = files
            .iter()
            .filter(|f| f.change != SnapshotChange::Deleted && !skipped.contains(&f.path))
            .map(|f| f.path.clone())
            .collect();
        let rows = files.into_iter().enumerate().map(|(i, file)| {
            let (badge, color) = match file.change {
                SnapshotChange::Added => ("Added", c.success),
                SnapshotChange::Modified => ("Changed", c.warning),
                SnapshotChange::Deleted => ("Deleted", c.destructive),
            };
            let shown = self.file.as_deref() == Some(file.path.as_str());
            let path = file.path.clone();
            let kept = !skipped.contains(&path);
            let deleting = file.change == SnapshotChange::Deleted;
            div()
                .id(("local-history.file", i))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(6.))
                .py(px(3.))
                .rounded(px(4.))
                .cursor_pointer()
                .when(shown, |row| row.bg(c.muted))
                .on_click(cx.listener({
                    let path = path.clone();
                    move |this, _, _, cx| this.show_file(path.clone(), cx)
                }))
                .child(
                    div()
                        .flex_none()
                        .w(px(58.))
                        .text_xs()
                        .text_color(color)
                        .child(badge),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_family(theme.fonts.mono.clone())
                        .child(path.clone()),
                )
                .child(
                    Button::new(("local-history.restore", i))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .label(if deleting { "Delete" } else { "Restore" })
                        .disabled(!kept || self.restoring.is_some())
                        .aria_label(SharedString::from(if deleting {
                            format!("Delete {path}, as in this snapshot")
                        } else {
                            format!("Restore {path}")
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.restore(vec![path.clone()], cx);
                        })),
                )
        });
        let preview = match &self.preview {
            Preview::Loading => muted("Loading…".to_owned()),
            Preview::Nothing => div().into_any_element(),
            Preview::Unavailable => muted(
                "No preview: the file is deleted in this snapshot, binary, or over 64 KB."
                    .to_owned(),
            ),
            Preview::Text(text) => div()
                .id("local-history.preview")
                .h_full()
                .overflow_y_scroll()
                .px(px(8.))
                .py(px(6.))
                .rounded(px(4.))
                .bg(c.muted)
                .text_xs()
                .font_family(theme.fonts.mono.clone())
                .children(text.lines().take(PREVIEW_LINES).map(|line| {
                    div()
                        .whitespace_nowrap()
                        .truncate()
                        .child(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            line.to_owned()
                        })
                }))
                .into_any_element(),
        };
        div()
            .flex_1()
            .min_w_0()
            .h(px(360.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(format!(
                                "{changed} {} against the commit you were on",
                                if changed == 1 {
                                    "file changed"
                                } else {
                                    "files changed"
                                }
                            )),
                    )
                    .child(
                        Button::new("local-history.restore-all")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Restore All")
                            .disabled(all.is_empty() || self.restoring.is_some())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.restore(all.clone(), cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("local-history.files")
                    .max_h(px(150.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .when(!skipped.is_empty(), |column| {
                column.child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .truncate()
                        .child(format!(
                            "Not kept (over 1 MB or Git LFS): {}",
                            skipped.join(", ")
                        )),
                )
            })
            .child(div().flex_1().min_h_0().child(preview))
            .into_any_element()
    }
}

impl Render for LocalHistoryDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let body = match &self.status {
            Status::Loading => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading local history…")
                .into_any_element(),
            Status::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Status::Ready(list) if list.is_empty() => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(if self.enabled {
                    "No snapshots yet. Bonsai takes one when files change and then stay unchanged for half a minute."
                } else {
                    "Local history is off for this repository. Snapshots taken before stay until they expire."
                })
                .into_any_element(),
            Status::Ready(_) => div()
                .flex()
                .gap(px(12.))
                .child(self.render_list(&theme, cx))
                .child(self.render_files(&theme, cx))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("local-history.title", cx).child("Local History"))
            .child(dialog_description("local-history.description", cx).child(
                "While a repository is open, Bonsai quietly keeps snapshots of your uncommitted changes, so work lost to an editor, a reset or a checkout in Terminal can come back. Snapshots stay up to 7 days, thinned to one an hour after the first two hours, and never leave this Mac. Files over 1 MB and Git LFS files aren't kept.",
            ))
            .child(body)
            .when_some(self.note.clone(), |column, (note, error)| {
                column.child(
                    div()
                        .text_xs()
                        .text_color(if error { c.destructive } else { c.muted_foreground })
                        .child(note),
                )
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("local-history.toggle")
                            .variant(ButtonVariant::Ghost)
                            .label(if self.enabled {
                                "Turn Off for This Repository"
                            } else {
                                "Turn On for This Repository"
                            })
                            .on_click({
                                let on = !self.enabled;
                                cx.listener(move |this, _, _, cx| this.set_enabled(on, cx))
                            }),
                    )
                    .when(self.enabled, |footer| {
                        footer.child(
                            Button::new("local-history.now")
                                .variant(ButtonVariant::Outline)
                                .label("Snapshot Now")
                                .on_click(cx.listener(|this, _, _, cx| this.snapshot_now(cx))),
                        )
                    })
                    .child(
                        Button::new("local-history.close")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(LocalHistoryEvent::Done))),
                    ),
            )
    }
}
