//! Get Ready to Work Offline: what this repository would still fetch from
//! a server (new commits, older history, file versions, Git LFS files,
//! submodules), checked on this Mac and downloaded in one go.

use std::fmt::Write as _;

use bonsai_git::{
    CancelToken, OfflineFiles, OfflineLfs, OfflinePlan, OfflineReadiness, OfflineScope,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use crate::{
    activity_panel::ago,
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        progress::Progress,
        theme::UiTheme,
    },
};

/// The operation that downloads for offline use.
pub const PREPARE_OFFLINE: &str = "Download for offline use";

/// How many submodules are named before "and N more".
const LISTED: usize = 4;

pub enum OfflineEvent {
    Done,
}

pub struct OfflineDialog {
    model: Entity<RepositoryModel>,
    readiness: Option<Result<OfflineReadiness, SharedString>>,
    /// What the person chose to download, seeded from what's needed.
    plan: OfflinePlan,
    error: Option<SharedString>,
    /// Counts reads, so an older one finishing late is dropped.
    generation: usize,
    /// Stops a read when the dialog closes: on a big history it can take
    /// a while.
    read_cancel: Option<CancelToken>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OfflineEvent> for OfflineDialog {}

impl Drop for OfflineDialog {
    fn drop(&mut self) {
        if let Some(cancel) = self.read_cancel.take() {
            cancel.cancel();
        }
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

impl OfflineDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if let RepositoryEvent::OperationFinished { name, error, .. } = event
                    && name.as_ref() == PREPARE_OFFLINE
                {
                    this.error = error
                        .clone()
                        .filter(|error| error.as_ref() != bonsai_git::Error::Cancelled.to_string());
                    this.read(cx);
                }
            }),
            // Progress lands on the model while a download runs.
            cx.observe(&model, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            model,
            readiness: None,
            plan: OfflinePlan::default(),
            error: None,
            generation: 0,
            read_cancel: None,
            _subscriptions: subscriptions,
        };
        this.read(cx);
        this
    }

    #[must_use]
    pub fn readiness(&self) -> Option<&OfflineReadiness> {
        self.readiness.as_ref().and_then(|r| r.as_ref().ok())
    }

    #[must_use]
    pub fn plan(&self) -> OfflinePlan {
        self.plan
    }

    pub fn set_plan(&mut self, plan: OfflinePlan, cx: &mut Context<Self>) {
        self.plan = plan;
        cx.notify();
    }

    /// Whether the download is running or waiting its turn.
    fn running(&self, cx: &Context<Self>) -> bool {
        self.model.read(cx).is_pending(PREPARE_OFFLINE)
    }

    /// Whether the download is the operation running now, not waiting.
    fn started(&self, cx: &Context<Self>) -> bool {
        self.model
            .read(cx)
            .running()
            .is_some_and(|running| running.as_ref() == PREPARE_OFFLINE)
    }

    /// Checks again what's missing.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.read_cancel.take() {
            cancel.cancel();
        }
        self.generation += 1;
        let generation = self.generation;
        let cancel = CancelToken::new();
        self.read_cancel = Some(cancel.clone());
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.offline_readiness(Some(cancel)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.read_cancel = None;
                if let Ok(readiness) = &result {
                    let before = this.plan;
                    let checked_before = this.readiness().is_some();
                    let mut plan = OfflinePlan::needed(readiness);
                    // Keep what the person unticked, and their choice of
                    // every branch's file versions.
                    if checked_before {
                        plan.fetch &= before.fetch;
                        plan.full_history &= before.full_history;
                        plan.lfs &= before.lfs;
                        plan.submodules &= before.submodules;
                        if before.files.is_none() {
                            plan.files = None;
                        }
                    }
                    if before.files == Some(OfflineScope::All)
                        && readiness.files.as_ref().is_some_and(|files| files.all > 0)
                    {
                        plan.files = Some(OfflineScope::All);
                    }
                    this.plan = plan;
                }
                this.readiness = Some(result.map_err(|error| error.to_string().into()));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Downloads what the plan names, one step after another.
    pub fn download(&mut self, cx: &mut Context<Self>) {
        if self.plan.is_empty() || self.running(cx) {
            return;
        }
        self.error = None;
        let plan = self.plan;
        self.model.update(cx, |model, cx| {
            model.run_network(
                PREPARE_OFFLINE,
                move |repository, progress, cancel| {
                    let failures =
                        repository.prepare_offline(plan, Some(progress), Some(cancel))?;
                    if failures.is_empty() {
                        return Ok(());
                    }
                    let mut message = if failures.len() == 1 {
                        "One download didn't finish".to_owned()
                    } else {
                        format!("{} downloads didn't finish", failures.len())
                    };
                    for failure in failures {
                        let _ = write!(message, "\n{}: {}", failure.step, failure.error);
                    }
                    Err(bonsai_git::Error::Refused(message))
                },
                cx,
            );
        });
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.running(cx) {
            self.model
                .update(cx, |model, cx| model.cancel_named(PREPARE_OFFLINE, cx));
        }
    }
}

/// What a row says about the file versions a partial clone left behind.
fn files_detail(files: &OfflineFiles) -> String {
    if !files.complete && files.branch == 0 {
        return "This is a partial clone. More file versions may be missing once older history arrives.".to_owned();
    }
    let at_least = if files.complete { "" } else { "at least " };
    if files.branch == 0 {
        if files.all == 0 {
            return "Every file version is here.".to_owned();
        }
        return format!(
            "This branch has every file version. Other branches and older work leave {} on the server.",
            plural(files.all, "file version", "file versions")
        );
    }
    format!(
        "This is a partial clone. This branch and its upstream leave {at_least}{} on the server, {at_least}{} across everything kept here.",
        plural(files.branch, "file version", "file versions"),
        files.all
    )
}

impl Render for OfflineDialog {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let running = self.running(cx);
        // Shown counts are from before the last download until this ends.
        let checking = self.read_cancel.is_some() && self.readiness.is_some();
        let muted = c.muted_foreground;
        let row = |id: &'static str,
                   checkbox: Option<Checkbox>,
                   label: &'static str,
                   detail: String,
                   ready: bool| {
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .py(px(6.))
                .border_b_1()
                .border_color(c.border)
                .child(div().pt(px(2.)).w(px(16.)).map(|slot| {
                    match checkbox {
                        Some(checkbox) => slot.child(checkbox),
                        None => slot
                            .text_color(c.success)
                            .child(if ready { "✓" } else { "" }),
                    }
                }))
                .child(
                    div()
                        .id(id)
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_sm()
                        .child(label)
                        .child(div().text_xs().text_color(muted).child(detail)),
                )
        };
        let body = match &self.readiness {
            None => div()
                .text_sm()
                .text_color(muted)
                .child("Checking what this Mac has…")
                .into_any_element(),
            Some(Err(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(readiness)) => {
                let plan = self.plan;
                let mut rows = Vec::new();
                // New commits.
                let fetched = readiness.last_fetch.map_or_else(
                    || {
                        format!(
                            "No fetch recorded here yet. Remotes: {}.",
                            readiness.remotes.join(", ")
                        )
                    },
                    |at| {
                        format!(
                            "Last fetched {} from {}.",
                            ago(at),
                            readiness.remotes.join(", ")
                        )
                    },
                );
                rows.push(if readiness.remotes.is_empty() {
                    row(
                        "offline.fetch",
                        None,
                        "New commits",
                        "No remotes to fetch from.".to_owned(),
                        true,
                    )
                } else {
                    row(
                        "offline.fetch",
                        Some(
                            Checkbox::new("offline.fetch.check")
                                .checked(plan.fetch)
                                .disabled(running)
                                .aria_label("Fetch new commits")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.plan.fetch = *checked;
                                    cx.notify();
                                })),
                        ),
                        "New commits",
                        fetched,
                        false,
                    )
                });
                // Older history.
                rows.push(if readiness.shallow {
                    row(
                        "offline.history",
                        Some(
                            Checkbox::new("offline.history.check")
                                .checked(plan.full_history)
                                .disabled(running)
                                .aria_label("Fetch older history")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.plan.full_history = *checked;
                                    cx.notify();
                                })),
                        ),
                        "Older history",
                        "This is a shallow clone: older commits aren't here.".to_owned(),
                        false,
                    )
                } else {
                    row(
                        "offline.history",
                        None,
                        "Older history",
                        "All of it is here.".to_owned(),
                        true,
                    )
                });
                // File versions.
                if let Some(files) = &readiness.files {
                    let needed = files.branch > 0 || !files.complete;
                    let others = files.all > files.branch || !files.complete;
                    rows.push(
                        row(
                            "offline.files",
                            (needed || others).then(|| {
                                Checkbox::new("offline.files.check")
                                    .checked(plan.files.is_some())
                                    .disabled(running)
                                    .aria_label("Download file versions")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.plan.files = checked.then_some(OfflineScope::Branch);
                                        cx.notify();
                                    }))
                            }),
                            "File versions",
                            files_detail(files),
                            !needed,
                        )
                        .when(others, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .pt(px(2.))
                                    .text_xs()
                                    .child(
                                        Checkbox::new("offline.files.all")
                                            .checked(plan.files == Some(OfflineScope::All))
                                            .disabled(running)
                                            .aria_label("Include every branch")
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.plan.files = Some(if *checked {
                                                        OfflineScope::All
                                                    } else {
                                                        OfflineScope::Branch
                                                    });
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child("Include every branch"),
                            )
                        }),
                    );
                }
                // Git LFS files.
                if let Some(lfs) = &readiness.lfs {
                    let detail = match lfs {
                        OfflineLfs::NotInstalled => {
                            "Some files are kept with Git LFS, which isn't installed. Install it with “brew install git-lfs”, then check again.".to_owned()
                        }
                        OfflineLfs::Unknown => {
                            "Git LFS files can be counted once file versions are downloaded.".to_owned()
                        }
                        OfflineLfs::Missing {
                            files: 0,
                            placeholders: 0,
                        } => "All of this branch's large files are here.".to_owned(),
                        OfflineLfs::Missing {
                            files,
                            placeholders,
                        } => {
                            let mut text = if *files == 0 {
                                String::new()
                            } else {
                                format!(
                                    "{} downloaded for this branch and its upstream.",
                                    plural(*files, "file isn't", "files aren't")
                                )
                            };
                            if *placeholders > 0 {
                                if !text.is_empty() {
                                    text.push(' ');
                                }
                                let _ = write!(
                                    text,
                                    "{} placeholders; downloading fills them in.",
                                    plural(*placeholders, "checked-out file is", "checked-out files are")
                                );
                            }
                            text
                        }
                    };
                    // Git LFS downloads from a remote.
                    let needed = lfs.needed() && !readiness.remotes.is_empty();
                    rows.push(row(
                        "offline.lfs",
                        needed.then(|| {
                            Checkbox::new("offline.lfs.check")
                                .checked(plan.lfs)
                                .disabled(running)
                                .aria_label("Download Git LFS files")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.plan.lfs = *checked;
                                    cx.notify();
                                }))
                        }),
                        "Large files (Git LFS)",
                        detail,
                        !needed && !matches!(lfs, OfflineLfs::NotInstalled),
                    ));
                }
                // Submodules.
                if !readiness.submodules.is_empty() {
                    let mut names = readiness
                        .submodules
                        .iter()
                        .take(LISTED)
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    if readiness.submodules.len() > LISTED {
                        names = format!("{names} and {} more", readiness.submodules.len() - LISTED);
                    }
                    rows.push(row(
                        "offline.submodules",
                        Some(
                            Checkbox::new("offline.submodules.check")
                                .checked(plan.submodules)
                                .disabled(running)
                                .aria_label("Clone submodules")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.plan.submodules = *checked;
                                    cx.notify();
                                })),
                        ),
                        "Submodules",
                        format!(
                            "{} not cloned yet: {names}.",
                            plural(readiness.submodules.len(), "submodule is", "submodules are")
                        ),
                        false,
                    ));
                }
                let lfs_uninstalled = matches!(readiness.lfs, Some(OfflineLfs::NotInstalled));
                let summary = if checking {
                    "Checking again…"
                } else if readiness.ready() && lfs_uninstalled {
                    "Everything this branch needs from the server is here, but Git LFS needs installing to read its large files."
                } else if readiness.ready() && !plan.fetch {
                    "Everything this branch needs is on this Mac."
                } else if readiness.ready() {
                    "Everything this branch needs is on this Mac. Fetch before you go to get the latest commits."
                } else {
                    "Some of what this branch needs is still on the server."
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().text_sm().child(summary))
                    .child(div().flex().flex_col().children(rows))
                    .child(div().text_xs().text_color(muted).child(
                        "Your files, and submodules you've already cloned, stay as they are.",
                    ))
                    .into_any_element()
            }
        };
        let progress = running.then(|| {
            if !self.started(cx) {
                let waiting = self
                    .model
                    .read(cx)
                    .running()
                    .map_or("Waiting…".to_owned(), |other| {
                        format!("Waiting for {other} to finish…")
                    });
                return Progress::new("offline.progress").value(0.).label(waiting);
            }
            let progress = self.model.read(cx).progress();
            let (value, label) = progress.as_ref().map_or((0., "Starting…".to_owned()), |p| {
                let label = match (p.done, p.total) {
                    (Some(done), Some(total)) => format!("{} {done} of {total}", p.phase),
                    _ => p.phase.clone(),
                };
                let fraction = p
                    .overall()
                    .or_else(|| p.percent.map(|percent| f32::from(percent) / 100.))
                    .unwrap_or(0.);
                (f64::from(fraction) * 100., label)
            });
            Progress::new("offline.progress").value(value).label(label)
        });
        let can_download = !self.plan.is_empty() && self.readiness().is_some() && !checking;
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(14.))
            .child(dialog_title("offline.title", cx).child("Get Ready to Work Offline"))
            .child(dialog_description("offline.description", cx).child(
                "Download what Bonsai would otherwise fetch from a server when you read history, switch branches or build, so it all works without a connection.",
            ))
            .child(body)
            .children(progress)
            .when_some(self.error.clone(), |column, error| {
                column.child(
                    div()
                        .id("offline.error")
                        .w_full()
                        .max_h(px(96.))
                        .overflow_y_scroll()
                        .text_xs()
                        .text_color(c.destructive)
                        .child(error),
                )
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("offline.check-again")
                            .variant(ButtonVariant::Ghost)
                            .label("Check Again")
                            .disabled(running || self.read_cancel.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.read(cx))),
                    )
                    .child(
                        Button::new("offline.close")
                            .variant(ButtonVariant::Outline)
                            .label("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OfflineEvent::Done))),
                    )
                    .child(if running {
                        Button::new("offline.stop")
                            .label("Stop")
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    } else {
                        Button::new("offline.download")
                            .label("Download")
                            .disabled(!can_download)
                            .on_click(cx.listener(|this, _, _, cx| this.download(cx)))
                    }),
            )
    }
}
