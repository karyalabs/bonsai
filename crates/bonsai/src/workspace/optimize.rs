//! Optimize Repository: how much room the repository's objects take, and
//! packing them tighter with `git gc`.

use bonsai_git::{
    CancelToken, DiskUsage, FreeHistoryBlocker, LfsPruneBlocker, LfsStorage, StorageStats,
};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    files::byte_size,
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

/// The operation's name, which the dialog watches for.
pub const OPTIMIZE: &str = "Optimize repository";
/// Downloading what a partial clone left on the server.
pub const DOWNLOAD: &str = "Download missing files";
/// Deleting local copies of old Git LFS files the server has.
pub const PRUNE_LFS: &str = "Free Git LFS space";
/// Letting go of Git's recovery history now, then optimizing.
pub const FREE_HISTORY: &str = "Free recovery history";
/// Copying in the objects this repository borrows from another one.
pub const COPY_BORROWED: &str = "Copy borrowed objects";

/// What a partial clone left on the server: file versions missing from
/// the current branch's history, and from all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftOnServer {
    pub branch: usize,
    pub all: usize,
    /// False when folders were left on the server too, so their contents
    /// aren't counted yet.
    pub complete: bool,
}

pub enum OptimizeEvent {
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptimizeStatus {
    Measuring,
    Ready(StorageStats),
    Optimizing(StorageStats),
    /// Before and after.
    Finished(StorageStats, StorageStats),
    Failed(SharedString),
}

// Independent switches: the thorough box, and three short-lived states.
#[allow(clippy::struct_excessive_bools)]
pub struct OptimizeDialog {
    model: Entity<RepositoryModel>,
    status: OptimizeStatus,
    thorough: bool,
    /// For a partial clone, what it left on the server.
    left: Option<LeftOnServer>,
    /// While downloading, whether it is everything (or this branch's).
    downloading: Option<bool>,
    download_error: Option<SharedString>,
    /// Set once a download made the partial clone a full one.
    made_full: bool,
    /// Stops counting what is left when the dialog closes: on a big
    /// history it can take a while.
    left_cancel: Option<CancelToken>,
    /// What Git LFS keeps here, for a repository that uses it.
    lfs: Option<LfsStorage>,
    /// Why Git LFS couldn't be read last time, and stops that read when
    /// the dialog closes.
    lfs_error: Option<SharedString>,
    lfs_cancel: Option<CancelToken>,
    /// What each branch, stashes and undo alone hold.
    usage: Option<DiskUsage>,
    usage_cancel: Option<CancelToken>,
    /// While old LFS files are being deleted, and why it last failed.
    pruning: bool,
    prune_error: Option<SharedString>,
    /// Asking whether to let go of the recovery history now.
    confirm_free: bool,
    /// What stops that now, read with the breakdown.
    free_blocker: Option<FreeHistoryBlocker>,
    /// Object folders this repository borrows from (alternates), and
    /// why copying them in last failed.
    borrowed: Vec<std::path::PathBuf>,
    borrow_error: Option<SharedString>,
    _events: Subscription,
}

impl EventEmitter<OptimizeEvent> for OptimizeDialog {}

impl Drop for OptimizeDialog {
    fn drop(&mut self) {
        if let Some(cancel) = self.left_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.lfs_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.usage_cancel.take() {
            cancel.cancel();
        }
    }
}

impl OptimizeDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            let RepositoryEvent::OperationFinished { name, error, .. } = event else {
                return;
            };
            // Any operation may have finished or paused one.
            this.read_blocker(cx);
            if name.as_ref() == DOWNLOAD {
                // Stays "downloading" until the new count is in.
                this.download_error = error
                    .clone()
                    .filter(|error| error.as_ref() != bonsai_git::Error::Cancelled.to_string());
                if matches!(this.status, OptimizeStatus::Ready(_)) {
                    this.measure(cx);
                }
                this.measure_left(cx);
                cx.notify();
            } else if name.as_ref() == PRUNE_LFS {
                this.pruning = false;
                this.prune_error = error
                    .clone()
                    .filter(|error| error.as_ref() != bonsai_git::Error::Cancelled.to_string());
                this.measure_lfs(cx);
                this.measure_usage(cx);
                if matches!(this.status, OptimizeStatus::Ready(_)) {
                    this.measure(cx);
                }
                cx.notify();
            } else if name.as_ref() == COPY_BORROWED {
                this.borrow_error.clone_from(error);
                this.measure_borrowed(cx);
                if matches!(this.status, OptimizeStatus::Ready(_)) {
                    this.measure(cx);
                }
                cx.notify();
            } else if name.as_ref() == OPTIMIZE || name.as_ref() == FREE_HISTORY {
                this.confirm_free = false;
                if let Some(error) = error {
                    this.status = OptimizeStatus::Failed(error.clone());
                    cx.notify();
                } else {
                    this.measure(cx);
                    this.measure_usage(cx);
                    // Files only the recovery history kept may be prunable now.
                    if name.as_ref() == FREE_HISTORY {
                        this.measure_lfs(cx);
                    }
                }
            }
        });
        let mut this = Self {
            model,
            status: OptimizeStatus::Measuring,
            thorough: false,
            left: None,
            downloading: None,
            download_error: None,
            made_full: false,
            left_cancel: None,
            lfs: None,
            lfs_error: None,
            lfs_cancel: None,
            usage: None,
            usage_cancel: None,
            pruning: false,
            prune_error: None,
            confirm_free: false,
            free_blocker: None,
            borrowed: Vec::new(),
            borrow_error: None,
            _events: events,
        };
        this.measure_borrowed(cx);
        this.measure(cx);
        this.measure_left(cx);
        this.measure_lfs(cx);
        this.measure_usage(cx);
        this
    }

    #[must_use]
    pub fn status(&self) -> &OptimizeStatus {
        &self.status
    }

    pub fn set_thorough(&mut self, thorough: bool, cx: &mut Context<Self>) {
        self.thorough = thorough;
        cx.notify();
    }

    fn measure(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.storage_stats() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = match (result, &this.status) {
                    (Err(error), _) => OptimizeStatus::Failed(error.to_string().into()),
                    (Ok(after), OptimizeStatus::Optimizing(before)) => {
                        OptimizeStatus::Finished(*before, after)
                    }
                    (Ok(stats), _) => OptimizeStatus::Ready(stats),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Counts what a partial clone left on the server, after the sizes so
    /// a long count doesn't hold them up.
    fn measure_left(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.left_cancel.take() {
            cancel.cancel();
        }
        let cancel = CancelToken::new();
        self.left_cancel = Some(cancel.clone());
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let cancel = cancel.clone();
            async move { left_on_server(&repository, &cancel) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // A newer count replaced this one, or the dialog closed.
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.made_full |= this.downloading == Some(true)
                    && this.download_error.is_none()
                    && this.left.is_some()
                    && matches!(result, Ok(None));
                this.left = result.ok().flatten();
                this.downloading = None;
                this.left_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads how much room Git LFS files take, and how much a prune frees.
    /// Waits for a prune under way, which measures again when it ends.
    fn measure_lfs(&mut self, cx: &mut Context<Self>) {
        if self.model.read(cx).is_pending(PRUNE_LFS) {
            return;
        }
        if let Some(cancel) = self.lfs_cancel.take() {
            cancel.cancel();
        }
        let cancel = CancelToken::new();
        self.lfs_cancel = Some(cancel.clone());
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let cancel = cancel.clone();
            async move { repository.lfs_storage(Some(cancel)) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // A newer read replaced this one, or the dialog closed.
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(lfs) => {
                        this.lfs = lfs;
                        this.lfs_error = None;
                    }
                    // Keep what was read before, and say why it's stale.
                    Err(error) => this.lfs_error = Some(error.to_string().into()),
                }
                this.lfs_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads what each branch, stashes and undo alone hold. A failure
    /// just leaves the breakdown out: it's a hint, not the point.
    fn measure_usage(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.usage_cancel.take() {
            cancel.cancel();
        }
        let cancel = CancelToken::new();
        self.usage_cancel = Some(cancel.clone());
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let cancel = cancel.clone();
            async move {
                (
                    repository.disk_usage(None, Some(&cancel)),
                    repository.free_history_blocker(),
                )
            }
        });
        cx.spawn(async move |this, cx| {
            let (result, blocker) = task.await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.usage = result.ok();
                this.free_blocker = blocker;
                this.usage_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn usage(&self) -> Option<&DiskUsage> {
        self.usage.as_ref()
    }

    #[must_use]
    pub fn lfs(&self) -> Option<&LfsStorage> {
        self.lfs.as_ref()
    }

    /// Deletes local copies of old LFS files once the server confirms it
    /// has them.
    pub fn prune_lfs(&mut self, cx: &mut Context<Self>) {
        if !self.can_prune(cx) {
            return;
        }
        self.pruning = true;
        self.prune_error = None;
        self.model.update(cx, |model, cx| {
            model.run_network(
                PRUNE_LFS,
                move |repository, _, cancel| repository.lfs_prune(Some(cancel)),
                cx,
            );
        });
        cx.notify();
    }

    fn measure_borrowed(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.borrowed_objects() });
        cx.spawn(async move |this, cx| {
            let borrowed = task.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.borrowed = borrowed;
                cx.notify();
            });
        })
        .detach();
    }

    /// The object folders this repository borrows from.
    #[must_use]
    pub fn borrowed(&self) -> &[std::path::PathBuf] {
        &self.borrowed
    }

    /// Copies the borrowed objects in, so this repository stands alone.
    pub fn copy_borrowed(&mut self, cx: &mut Context<Self>) {
        if self.borrowed.is_empty() || self.busy(cx) {
            return;
        }
        self.borrow_error = None;
        self.model.update(cx, |model, cx| {
            model.run(
                COPY_BORROWED,
                bonsai_git::Repository::stop_borrowing_objects,
                cx,
            );
        });
        cx.notify();
    }

    fn borrowed_row(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let copying = self.model.read(cx).is_pending(COPY_BORROWED);
        let places = self
            .borrowed
            .iter()
            .map(|path| {
                // Name the repository, not its objects folder.
                let shown = path
                    .ancestors()
                    .find(|dir| {
                        dir.file_name()
                            .is_some_and(|name| name != "objects" && name != ".git")
                    })
                    .unwrap_or(path);
                super::only_here::home_relative(shown)
            })
            .collect::<Vec<_>>()
            .join(", ");
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(6.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_sm()
                    .child(div().text_color(c.muted_foreground).child("Borrowed objects"))
                    .child(match self.borrowed.len() {
                        1 => "From 1 other repository".to_owned(),
                        n => format!("From {n} other repositories"),
                    }),
            )
            .child(div().text_xs().text_color(c.muted_foreground).child(format!(
                "Part of this repository's history is stored in {places}. If that is deleted or cleaned up, this repository breaks. Copying those objects here makes this one stand alone, and takes more space."
            )))
            .when_some(self.borrow_error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                div().flex().child(
                    Button::new("optimize.copy-borrowed")
                        .variant(ButtonVariant::Outline)
                        .label(if copying {
                            "Copying…"
                        } else {
                            "Copy Them Here"
                        })
                        .disabled(copying || self.busy(cx))
                        .on_click(cx.listener(|this, _, _, cx| this.copy_borrowed(cx))),
                ),
            )
    }

    #[must_use]
    pub fn left_on_server(&self) -> Option<LeftOnServer> {
        self.left
    }

    /// Whether nothing else is running that a prune would get in the way of.
    fn can_prune(&self, cx: &Context<Self>) -> bool {
        !self.busy(cx)
            && !matches!(
                self.status,
                OptimizeStatus::Measuring | OptimizeStatus::Optimizing(_)
            )
            && self.lfs_cancel.is_none()
            && self
                .lfs
                .as_ref()
                .is_some_and(|lfs| lfs.blocker.is_none() && lfs.prunable > 0)
    }

    /// Whether a download is under way, also one started before the
    /// dialog was last closed.
    fn busy(&self, cx: &Context<Self>) -> bool {
        self.downloading.is_some()
            || self.pruning
            || self.model.read(cx).is_pending(DOWNLOAD)
            || self.model.read(cx).is_pending(PRUNE_LFS)
    }

    /// Downloads the file versions a partial clone left on the server: for
    /// the current branch's history, or all of them, making it a full
    /// clone. Measures again after.
    pub fn download(&mut self, everything: bool, cx: &mut Context<Self>) {
        if self.busy(cx) || !matches!(self.status, OptimizeStatus::Ready(_)) {
            return;
        }
        self.downloading = Some(everything);
        self.download_error = None;
        self.model.update(cx, |model, cx| {
            model.run_network(
                DOWNLOAD,
                move |repository, progress, cancel| {
                    if everything {
                        return repository.make_full_clone(Some(progress), Some(cancel));
                    }
                    repository.download_history(&["HEAD".to_owned()], Some(progress), Some(cancel))
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Packs the repository with `git gc`, then measures it again.
    pub fn optimize(&mut self, cx: &mut Context<Self>) {
        let OptimizeStatus::Ready(before) = self.status else {
            return;
        };
        // Packing while files arrive would measure before it ran.
        if self.busy(cx) {
            return;
        }
        self.status = OptimizeStatus::Optimizing(before);
        self.confirm_free = false;
        let thorough = self.thorough;
        self.model.update(cx, |model, cx| {
            model.run(
                OPTIMIZE,
                move |repository| repository.optimize(thorough),
                cx,
            );
        });
        cx.notify();
    }

    /// Asks, or stops asking, whether to let go of the recovery history.
    pub fn set_confirm_free(&mut self, confirm: bool, cx: &mut Context<Self>) {
        self.confirm_free = confirm;
        if confirm {
            self.read_blocker(cx);
        }
        cx.notify();
    }

    /// Reads again what stops freeing the recovery history: a paused
    /// operation finished elsewhere, or one started.
    fn read_blocker(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.free_history_blocker() });
        cx.spawn(async move |this, cx| {
            let blocker = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.free_blocker != blocker {
                    this.free_blocker = blocker;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Lets go of Git's recovery history now and optimizes, once asked:
    /// what only it kept is deleted for good, so undo starts over too.
    pub fn free_history(&mut self, cx: &mut Context<Self>) {
        let OptimizeStatus::Ready(before) = self.status else {
            return;
        };
        if !self.confirm_free || self.busy(cx) || self.free_blocker.is_some() {
            return;
        }
        self.confirm_free = false;
        self.status = OptimizeStatus::Optimizing(before);
        let thorough = self.thorough;
        self.model.update(cx, |model, cx| {
            model.run_with(
                FREE_HISTORY,
                // It deletes what undo would go back to.
                UndoHints {
                    irreversible: true,
                    ..UndoHints::default()
                },
                move |repository| repository.free_recovery_history(thorough),
                cx,
            );
        });
        cx.notify();
    }
}

/// What a partial clone left on the server; `None` for a full clone.
fn left_on_server(
    repository: &bonsai_git::Repository,
    cancel: &CancelToken,
) -> bonsai_git::Result<Option<LeftOnServer>> {
    let Some(all) = repository.missing_files(&[], Some(cancel.clone()))? else {
        return Ok(None);
    };
    // A new repository has no branch history yet.
    let branch = repository
        .missing_files(&["HEAD".to_owned()], Some(cancel.clone()))
        .map_or(0, |branch| branch.map_or(0, |branch| branch.objects.len()));
    if cancel.is_cancelled() {
        return Err(bonsai_git::Error::Cancelled);
    }
    Ok(Some(LeftOnServer {
        branch,
        all: all.objects.len(),
        complete: all.complete,
    }))
}

/// Whether Git has the changed-path index that speeds up file history.
fn index_line(stats: &StorageStats) -> String {
    match stats.path_index {
        bonsai_git::PathIndex::Built => "Built".to_owned(),
        bonsai_git::PathIndex::Missing => "Not built yet".to_owned(),
        bonsai_git::PathIndex::Unavailable => "Not kept for this repository".to_owned(),
    }
}

/// "3021 objects in 3 packs, 12 loose", or "341 loose objects".
fn objects_line(stats: &StorageStats) -> String {
    let loose = stats.loose_objects;
    let packs = match stats.packs {
        0 => return format!("{loose} loose objects"),
        1 => "1 pack".to_owned(),
        n => format!("{n} packs"),
    };
    let loose = if loose == 0 {
        String::new()
    } else {
        format!(", {loose} loose")
    };
    format!("{} objects in {packs}{loose}", stats.packed_objects)
}

impl OptimizeDialog {
    /// A partial clone's file versions still on the server, with buttons
    /// to download them before going offline.
    fn left_on_server_row(&self, left: LeftOnServer, cx: &mut Context<Self>) -> gpui_kit::Div {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let ready = matches!(self.status, OptimizeStatus::Ready(_)) && !self.busy(cx);
        let versions = |n: usize| match (n, left.complete) {
            (1, true) => "1 file version".to_owned(),
            (n, true) => format!("{n} file versions"),
            (n, false) => format!("At least {n} files and folders"),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(6.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_sm()
                    .child(
                        div()
                            .text_color(c.muted_foreground)
                            .child("Left on the server"),
                    )
                    .child(if left.all == 0 {
                        "None".to_owned()
                    } else {
                        versions(left.all)
                    }),
            )
            .child(div().text_xs().text_color(c.muted_foreground).child(
                if left.all == 0 {
                    "This partial clone has everything now."
                } else {
                    "This is a partial clone: Git downloads older file versions when you look at them. Download them now to work offline. Submodules aren't included."
                },
            ))
            .when_some(self.download_error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .when(left.all > 0, |this| {
                this.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .when(left.branch > 0, |this| {
                            this.child(
                                Button::new("optimize.download.branch")
                                    .variant(ButtonVariant::Outline)
                                    .label(if self.downloading == Some(false) {
                                        "Downloading…".to_owned()
                                    } else {
                                        format!("Download This Branch's ({})", left.branch)
                                    })
                                    .disabled(!ready)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.download(false, cx)),
                                    ),
                            )
                        })
                        .child(
                            Button::new("optimize.download.all")
                                .variant(ButtonVariant::Outline)
                                .label(if self.downloading == Some(true) {
                                    "Downloading…"
                                } else {
                                    "Download All and Make Full"
                                })
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, _, cx| this.download(true, cx))),
                        ),
                )
            })
    }
}

impl OptimizeDialog {
    /// The branches, stashes and undo history that alone hold the most
    /// room; nothing when none holds any.
    fn usage_rows(&self, usage: &DiskUsage, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        const SHOWN: usize = 3;
        // Smaller than this is a commit or two: not worth a line.
        const NOTABLE: u64 = 16 * 1024;
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let branches: Vec<_> = usage
            .branches
            .iter()
            .filter(|branch| branch.bytes >= NOTABLE)
            .collect();
        let mut rows: Vec<(String, u64)> = branches
            .iter()
            .take(SHOWN)
            .map(|branch| (branch.name.clone(), branch.bytes))
            .collect();
        let rest: u64 = branches.iter().skip(SHOWN).map(|b| b.bytes).sum();
        let more = branches.len().saturating_sub(SHOWN);
        if more > 0 {
            rows.push((
                match more {
                    1 => "1 more branch".to_owned(),
                    n => format!("{n} more branches"),
                },
                rest,
            ));
        }
        if usage.stashes >= NOTABLE {
            rows.push(("Stashes".to_owned(), usage.stashes));
        }
        if usage.reflog_only >= NOTABLE {
            rows.push((
                "Kept for Recover Lost Commits".to_owned(),
                usage.reflog_only,
            ));
        }
        if rows.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .pt(px(6.))
                .child(div().text_sm().child("Where the room goes"))
                .children(rows.into_iter().map(|(label, bytes)| {
                    div()
                        .flex()
                        .justify_between()
                        .gap(px(12.))
                        .text_xs()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(c.muted_foreground)
                                .child(label),
                        )
                        .child(byte_size(bytes))
                }))
                .child(div().text_xs().text_color(c.muted_foreground).child(
                    "Deleting a branch or stash frees its room about a month later, once Git's recovery history lets go of it and you optimize.",
                ))
                .when(usage.reflog_only >= NOTABLE, |this| {
                    this.child(self.free_history_row(usage.reflog_only, cx))
                })
                .when(usage.unmeasured > 0, |this| {
                    this.child(div().text_xs().text_color(c.muted_foreground).child(
                        match usage.unmeasured {
                            1 => "1 more branch wasn't measured.".to_owned(),
                            n => format!("{n} more branches weren't measured."),
                        },
                    ))
                }),
        )
    }

    /// A button to let go of the recovery history now, which asks first.
    fn free_history_row(&self, bytes: u64, cx: &mut Context<Self>) -> gpui_kit::Div {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let ready = matches!(self.status, OptimizeStatus::Ready(_))
            && !self.busy(cx)
            && self.free_blocker.is_none();
        if let Some(blocker) = &self.free_blocker {
            return div()
                .pt(px(2.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(blocker.to_string());
        }
        if !self.confirm_free {
            return div().flex().pt(px(2.)).child(
                Button::new("optimize.free_history")
                    .variant(ButtonVariant::Outline)
                    .label(format!("Free {} Now…", byte_size(bytes)))
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.set_confirm_free(true, cx))),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(2.))
            .child(div().text_xs().text_color(c.destructive).child(
                "This deletes for good the commits you reset or rebased away, deleted branches, dropped stashes, lost files and Local History snapshots, in every worktree. Recover Lost Commits, Recover Lost Files and Local History can't bring them back, and Undo starts over. Your branches, tags and stashes stay. Close other Git apps working on this repository first.",
            ))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        Button::new("optimize.free_history.keep")
                            .variant(ButtonVariant::Outline)
                            .label("Keep It")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_confirm_free(false, cx)),
                            ),
                    )
                    .child(
                        Button::new("optimize.free_history.confirm")
                            .variant(ButtonVariant::Destructive)
                            .label(format!("Delete for Good and Free {}", byte_size(bytes)))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.free_history(cx))),
                    ),
            )
    }

    /// Room Git LFS files take here, with a button to free what old,
    /// pushed commits use.
    fn lfs_row(&self, lfs: &LfsStorage, cx: &mut Context<Self>) -> gpui_kit::Div {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let ready = self.can_prune(cx);
        let pruning = self.pruning || self.model.read(cx).is_pending(PRUNE_LFS);
        let files = match lfs.files {
            1 => "1 file".to_owned(),
            n => format!("{n} files"),
        };
        let hint: SharedString = match &lfs.blocker {
            Some(LfsPruneBlocker::SharedStorage(dir)) => format!(
                "Git LFS keeps files in {dir} (lfs.storage), which other repositories may share, so Bonsai doesn't free space here."
            )
            .into(),
            Some(LfsPruneBlocker::NoRemote(remote)) => format!(
                "Old LFS files are freed once a remote named {remote} has them, and there's no such remote here."
            )
            .into(),
            None if lfs.prunable == 0 => "Every LFS file here is still used by a recent or unpushed commit, a stash, another worktree or undo.".into(),
            None => "Old versions only earlier, pushed commits use can go. Git LFS first checks the server has each one, and downloads it again, when you're online, if you need it. Files of recent and unpushed commits, stashes, other worktrees and undo stay.".into(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(6.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_sm()
                    .child(div().text_color(c.muted_foreground).child("Git LFS files"))
                    .child(format!("{} in {files}", byte_size(lfs.bytes))),
            )
            .child(div().text_xs().text_color(c.muted_foreground).child(hint))
            .when_some(self.lfs_error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .when_some(self.prune_error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .when(
                lfs.blocker.is_none() && (lfs.prunable > 0 || pruning),
                |this| {
                    this.child(
                        div().flex().child(
                            Button::new("optimize.lfs.prune")
                                .variant(ButtonVariant::Outline)
                                .label(if pruning {
                                    "Checking with the server…".to_owned()
                                } else {
                                    format!(
                                        "Free about {} ({} old {})",
                                        byte_size(lfs.prunable_bytes),
                                        lfs.prunable,
                                        if lfs.prunable == 1 { "file" } else { "files" }
                                    )
                                })
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, _, cx| this.prune_lfs(cx))),
                        ),
                    )
                },
            )
    }
}

impl Render for OptimizeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let stat = |label: &str, value: String| {
            div()
                .flex()
                .justify_between()
                .text_sm()
                .child(div().text_color(c.muted_foreground).child(label.to_owned()))
                .child(value)
        };
        let body = match &self.status {
            OptimizeStatus::Measuring => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Measuring…"),
            OptimizeStatus::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone()),
            OptimizeStatus::Ready(stats) | OptimizeStatus::Optimizing(stats) => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(stat("Size", byte_size(stats.total_bytes())))
                .child(stat("Objects", objects_line(stats)))
                .child(stat("File history index", index_line(stats)))
                .when_some(
                    self.usage
                        .clone()
                        .and_then(|usage| self.usage_rows(&usage, cx)),
                    gpui_kit::ParentElement::child,
                )
                .when(
                    self.usage.is_none() && self.usage_cancel.is_some(),
                    |this| {
                        this.child(
                            div()
                                .pt(px(6.))
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child("Measuring where the room goes…"),
                        )
                    },
                )
                .when_some(self.left, |this, left| {
                    this.child(self.left_on_server_row(left, cx))
                })
                .when_some(self.lfs.clone(), |this, lfs| {
                    this.child(self.lfs_row(&lfs, cx))
                })
                .when(!self.borrowed.is_empty(), |this| {
                    this.child(self.borrowed_row(cx))
                })
                .when_some(
                    self.lfs_error.clone().filter(|_| self.lfs.is_none()),
                    |this, error| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.destructive)
                                .child(format!("Couldn't read Git LFS files: {error}")),
                        )
                    },
                )
                .when(self.made_full, |this| {
                    this.child(stat(
                        "Left on the server",
                        "None, it's a full clone now".to_owned(),
                    ))
                })
                .when(
                    matches!(self.status, OptimizeStatus::Ready(_)) && !stats.worth_optimizing(),
                    |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child("Already packed. A thorough pass may still save a little."),
                        )
                    },
                ),
            OptimizeStatus::Finished(before, after) => {
                let saved = before.total_bytes().saturating_sub(after.total_bytes());
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(stat(
                        "Size",
                        format!(
                            "{} → {}",
                            byte_size(before.total_bytes()),
                            byte_size(after.total_bytes())
                        ),
                    ))
                    .child(stat("Objects", objects_line(after)))
                    .child(stat("File history index", index_line(after)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if saved > 0 {
                                c.success
                            } else {
                                c.muted_foreground
                            })
                            .child(if saved > 0 {
                                format!("Saved {}.", byte_size(saved))
                            } else {
                                "It was already as small as it gets.".to_owned()
                            }),
                    )
            }
        };
        let ready = matches!(self.status, OptimizeStatus::Ready(_)) && !self.busy(cx);
        let optimizing = matches!(self.status, OptimizeStatus::Optimizing(_));
        let finished = matches!(
            self.status,
            OptimizeStatus::Finished(..) | OptimizeStatus::Failed(_)
        );
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("optimize.title", cx).child("Optimize Repository"))
            .child(dialog_description("optimize.description", cx).child(
                "Packs loose objects together and drops ones nothing refers to any more, with git gc, then indexes which files each commit changed, so file history and blame are faster. Your branches, stashes and history stay as they are.",
            ))
            .child(body)
            .when(!finished, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_sm()
                        .child(
                            Checkbox::new("optimize.thorough")
                                .checked(self.thorough)
                                .disabled(optimizing)
                                .aria_label("Thorough")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.set_thorough(*checked, cx);
                                })),
                        )
                        .child("Thorough (much slower, a little smaller)"),
                )
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("optimize.close")
                            .variant(if finished {
                                ButtonVariant::Default
                            } else {
                                ButtonVariant::Outline
                            })
                            .label(if finished { "Done" } else { "Cancel" })
                            .disabled(optimizing)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OptimizeEvent::Done))),
                    )
                    .when(!finished, |this| {
                        this.child(
                            Button::new("optimize.run")
                                .label(if optimizing { "Optimizing…" } else { "Optimize" })
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, _, cx| this.optimize(cx))),
                        )
                    }),
            )
    }
}
