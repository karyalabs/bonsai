//! The app-side state for one open repository (ADR 5).

mod activity;
mod local_history;
mod watcher;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use std::path::PathBuf;

use bonsai_git::{
    CancelToken, CloneProgress, CommandRecord, FileBackup, FileConflict, Head, Progress, RefState,
    Repository, ResetMode, Snapshot, Undo, UndoProgress, UndoStep, plan_undo,
};
use gpui_kit::{AppContext as _, Context, EventEmitter, SharedString, Task};

pub use activity::Activity;
use activity::ActivitySink;
pub use local_history::changed_paths;

/// How long the watcher waits for file events to settle before refreshing.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(200);

/// After this long a refresh no longer holds back the next one.
const STUCK_REFRESH: Duration = Duration::from_mins(1);

/// How many operations Undo can go back.
const UNDO_LIMIT: usize = 50;

type OperationFn = Box<dyn FnOnce(&Repository) -> bonsai_git::Result<()> + Send>;

struct PendingOperation {
    name: SharedString,
    run: OperationFn,
    network: Option<NetworkRun>,
    /// A background run, whose failure the workspace doesn't announce.
    quiet: bool,
    hints: UndoHints,
    history: UndoRole,
}

/// What an operation tells undo beyond the refs it changes.
#[derive(Clone, Debug, Default)]
pub struct UndoHints {
    /// Files to save before it runs, so a discard can be undone.
    pub backup: Vec<PathBuf>,
    /// The mode, when it's a reset, so undo restores the index the same way.
    pub reset: Option<ResetMode>,
    /// A hard reset to this revision: what it would overwrite is worked out
    /// and saved as it runs, since the lists on screen can be behind.
    pub hard_reset_to: Option<String>,
    /// It settles the conflicts in `backup`, which undo brings back.
    pub settles: bool,
    /// It aborts the operation in progress, which undo puts back.
    pub aborts: bool,
    /// It deletes the objects undo would need, as a history rewrite with
    /// `git gc` does: record no undo. Its own backup is the way back.
    pub irreversible: bool,
}

/// The refs before and after an operation, and the files it changed, as
/// saved before it and as it left them, and whether it settled conflicts.
/// Last, what brings the operation it aborted back.
type Recorded = ((RefState, RefState), SavedFiles, Option<UndoStep>);
type SavedFiles = Option<(Vec<FileBackup>, Vec<FileBackup>, bool)>;

/// How an operation relates to the undo history.
enum UndoRole {
    /// An ordinary operation: its undo is recorded.
    Record,
    /// It only reads this repository, such as copying from it: nothing to
    /// undo, and the undo history stays as it is.
    ReadOnly,
    /// Undoing one: its reverse becomes the redo.
    Undo(Undo, Arc<Mutex<UndoProgress>>),
    /// Redoing one: its reverse becomes the undo again.
    Redo(Undo, Arc<Mutex<UndoProgress>>),
}

/// What a finished operation means for undo, so the workspace can offer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoNote {
    None,
    /// It can be undone.
    Undoable,
    /// It was an undo, and can be redone.
    Redoable,
}

/// Progress and cancellation for an operation that talks to a remote.
#[derive(Clone)]
struct NetworkRun {
    progress: Arc<Mutex<Option<CloneProgress>>>,
    cancel: CancelToken,
}

/// Emitted by [`RepositoryModel`].
/// The name of the fetch [`RepositoryModel::fetch_in_background`] runs.
pub const BACKGROUND_FETCH: &str = "Fetch in the background";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryEvent {
    SnapshotChanged,
    /// Nothing in the snapshot changed but what some changed files hold:
    /// one was edited, or staged, again.
    FilesEdited,
    OperationFinished {
        name: SharedString,
        /// The error message when the operation failed.
        error: Option<SharedString>,
        /// Whether the app started it on its own, such as a background
        /// fetch, so a failure shouldn't interrupt the person.
        quiet: bool,
        undo: UndoNote,
    },
}

/// One open repository: its latest snapshot, its operation queue and its
/// activity log. Views observe it and keep only view state.
pub struct RepositoryModel {
    repository: Repository,
    snapshot: Option<Snapshot>,
    snapshot_error: Option<SharedString>,
    activity: Activity,
    sink: Arc<ActivitySink>,
    queue: VecDeque<PendingOperation>,
    running: Option<SharedString>,
    refresh_generation: u64,
    refresh_task: Option<Task<()>>,
    refresh_started: Option<Instant>,
    /// Something changed while a refresh was reading: read once more.
    refresh_again: bool,
    /// An abort is running. Its undo is only known once it's done.
    aborting: bool,
    /// Undo was asked for while one was.
    undo_abort_next: bool,
    operation_task: Option<Task<()>>,
    network: Option<NetworkRun>,
    progress_task: Option<Task<()>>,
    undo: Vec<Undo>,
    redo: Vec<Undo>,
    history: local_history::HistoryState,
    _watcher: Option<watcher::Watcher>,
}

impl EventEmitter<RepositoryEvent> for RepositoryModel {}

impl RepositoryModel {
    /// Opens the model, reads the first snapshot and, when `watch` is set,
    /// refreshes on file changes.
    pub fn new(repository: Repository, watch: bool, cx: &mut Context<Self>) -> Self {
        let sink = Arc::new(ActivitySink::default());
        let git = repository.git().clone().with_log(sink.clone());
        let repository = repository.with_git(git);
        let watcher = watch
            .then(|| watcher::Watcher::start(&repository, WATCH_DEBOUNCE, cx))
            .flatten();
        let mut this = Self {
            repository,
            snapshot: None,
            snapshot_error: None,
            activity: Activity::default(),
            sink,
            queue: VecDeque::new(),
            running: None,
            refresh_generation: 0,
            refresh_task: None,
            refresh_started: None,
            refresh_again: false,
            aborting: false,
            undo_abort_next: false,
            operation_task: None,
            network: None,
            progress_task: None,
            undo: Vec::new(),
            redo: Vec::new(),
            history: local_history::HistoryState::new(watch),
            _watcher: watcher,
        };
        this.refresh(cx);
        this
    }

    #[must_use]
    pub fn repository(&self) -> &Repository {
        &self.repository
    }

    /// The latest snapshot; `None` until the first read finishes.
    #[must_use]
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// The current branch's name; `None` when HEAD is detached.
    #[must_use]
    pub fn branch_name(&self) -> Option<String> {
        match &self.snapshot()?.head {
            Head::Branch { name, .. } => Some(name.clone()),
            Head::Detached { .. } => None,
        }
    }

    #[must_use]
    pub fn remote_names(&self) -> Vec<String> {
        self.snapshot()
            .map_or_default(|s| s.remotes.iter().map(|r| r.name.clone()).collect())
    }

    /// The name of the repository's folder, which a rewrite asks for.
    #[must_use]
    pub fn folder_name(&self) -> String {
        self.repository
            .root()
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned())
    }

    /// Why the latest snapshot read failed, if it did.
    #[must_use]
    pub fn snapshot_error(&self) -> Option<&SharedString> {
        self.snapshot_error.as_ref()
    }

    #[must_use]
    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    /// The operation running now, if any.
    #[must_use]
    pub fn running(&self) -> Option<&SharedString> {
        self.running.as_ref()
    }

    /// The latest progress of the running network operation.
    #[must_use]
    pub fn progress(&self) -> Option<CloneProgress> {
        self.network
            .as_ref()
            .and_then(|n| n.progress.lock().ok().and_then(|p| p.clone()))
    }

    /// Whether the running operation can be cancelled.
    #[must_use]
    pub fn can_cancel(&self) -> bool {
        self.network.is_some()
    }

    /// Cancels the running network operation.
    pub fn cancel_running(&mut self) {
        if let Some(network) = &self.network {
            network.cancel.cancel();
        }
    }

    /// Cancels the operation named `name`: stops it if it's running,
    /// takes it off the queue if it's waiting, and leaves any other
    /// operation alone.
    pub fn cancel_named(&mut self, name: &str, cx: &mut Context<Self>) {
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.as_ref() == name)
        {
            self.cancel_running();
            return;
        }
        let Some(index) = self
            .queue
            .iter()
            .position(|operation| operation.name.as_ref() == name)
        else {
            return;
        };
        if let Some(operation) = self.queue.remove(index) {
            if operation.hints.aborts {
                self.undo_abort_next = false;
            }
            cx.emit(RepositoryEvent::OperationFinished {
                name: operation.name,
                error: Some(bonsai_git::Error::Cancelled.to_string().into()),
                quiet: operation.quiet,
                undo: UndoNote::None,
            });
            cx.notify();
        }
    }

    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Whether an operation named `name` is running or waiting to run.
    #[must_use]
    pub fn is_pending(&self, name: &str) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.as_ref() == name)
            || self
                .queue
                .iter()
                .any(|operation| operation.name.as_ref() == name)
    }

    /// Reads a fresh snapshot in the background. One is read at a time:
    /// asked again meanwhile, it shows what it read and then reads once
    /// more, so files that keep changing (a build) can't hold every
    /// snapshot back. An operation that starts drops the result.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        // An operation refreshes when it finishes; reading mid-operation would
        // show a half-done state.
        if self.running.is_some() {
            // It may have read its last before what's asked about changed.
            self.refresh_again = true;
            return;
        }
        // One that hangs, as on a lost network volume, isn't waited for.
        let reading = self
            .refresh_started
            .is_some_and(|started| started.elapsed() < STUCK_REFRESH);
        if self.refresh_task.is_some() && reading {
            self.refresh_again = true;
            return;
        }
        self.refresh_started = Some(Instant::now());
        self.refresh_generation += 1;
        let generation = self.refresh_generation;
        let repository = self.repository.clone();
        let read = cx.background_spawn(async move { repository.snapshot() });
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.refresh_generation == generation && this.running.is_none() {
                    this.refresh_task = None;
                    this.apply_snapshot(result, cx);
                    if std::mem::take(&mut this.refresh_again) {
                        this.refresh(cx);
                    }
                }
            });
        }));
    }

    /// Queues a mutation. Operations run one at a time, in order, each ending
    /// with a fresh snapshot.
    pub fn run(
        &mut self,
        name: impl Into<SharedString>,
        operation: impl FnOnce(&Repository) -> bonsai_git::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.queue.push_back(PendingOperation {
            name: name.into(),
            run: Box::new(operation),
            network: None,
            quiet: false,
            hints: UndoHints::default(),
            history: UndoRole::Record,
        });
        self.pump(cx);
    }

    /// Like [`Self::run`], for an operation that only reads this
    /// repository: it records no undo and leaves Undo and Redo as they are.
    pub fn run_read_only(
        &mut self,
        name: impl Into<SharedString>,
        operation: impl FnOnce(&Repository) -> bonsai_git::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.queue.push_back(PendingOperation {
            name: name.into(),
            run: Box::new(operation),
            network: None,
            quiet: false,
            hints: UndoHints::default(),
            history: UndoRole::ReadOnly,
        });
        self.pump(cx);
    }

    /// Runs `work` in the background beside the operation queue, for work
    /// that isn't Git's and may take a while, like a custom command. It
    /// reports like an operation, without undo, and refreshes afterwards.
    pub fn run_beside(
        &mut self,
        name: impl Into<SharedString>,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let name = name.into();
        let task = cx.background_spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                cx.emit(RepositoryEvent::OperationFinished {
                    name,
                    error: result.err().map(SharedString::from),
                    quiet: false,
                    undo: UndoNote::None,
                });
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Like [`Self::run`], with hints that let undo reverse it exactly, such
    /// as the files a discard throws away.
    pub fn run_with(
        &mut self,
        name: impl Into<SharedString>,
        hints: UndoHints,
        operation: impl FnOnce(&Repository) -> bonsai_git::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.queue.push_back(PendingOperation {
            name: name.into(),
            run: Box::new(operation),
            network: None,
            quiet: false,
            hints,
            history: UndoRole::Record,
        });
        self.pump(cx);
    }

    /// The operation Undo would reverse, newest first.
    #[must_use]
    pub fn undo_name(&self) -> Option<&str> {
        self.undo.last().map(|undo| undo.name.as_str())
    }

    /// The operation Redo would repeat.
    #[must_use]
    pub fn redo_name(&self) -> Option<&str> {
        self.redo.last().map(|undo| undo.name.as_str())
    }

    /// Undoes the newest undoable operation. Returns false when there is none.
    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        // It means the abort, not what came before it.
        if self.aborting || self.queue.iter().any(|next| next.hints.aborts) {
            self.undo_abort_next = true;
            return true;
        }
        let Some(undo) = self.undo.pop() else {
            return false;
        };
        self.queue_history(format!("Undo {}", undo.name), UndoRole::Undo, undo, cx);
        true
    }

    /// Repeats the newest undone operation. Returns false when there is none.
    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(redo) = self.redo.pop() else {
            return false;
        };
        self.queue_history(format!("Redo {}", redo.name), UndoRole::Redo, redo, cx);
        true
    }

    fn queue_history(
        &mut self,
        name: String,
        role: fn(Undo, Arc<Mutex<UndoProgress>>) -> UndoRole,
        undo: Undo,
        cx: &mut Context<Self>,
    ) {
        let slot = Arc::new(Mutex::new(UndoProgress::default()));
        let result = slot.clone();
        let steps = undo.clone();
        self.queue.push_back(PendingOperation {
            name: name.into(),
            run: Box::new(move |repository| {
                let mut progress = UndoProgress::default();
                let reverse = repository.apply_undo_noting(&steps, &mut progress);
                if let Ok(mut slot) = result.lock() {
                    if let Ok(reverse) = &reverse {
                        progress.reverse.clone_from(reverse);
                    }
                    *slot = progress;
                }
                reverse.map(|_| ())
            }),
            network: None,
            quiet: false,
            hints: UndoHints::default(),
            history: role(undo, slot),
        });
        self.pump(cx);
    }

    /// Queues a fetch, pull, push or other remote operation, which reports
    /// progress and can be cancelled with [`Self::cancel_running`].
    pub fn run_network(
        &mut self,
        name: impl Into<SharedString>,
        operation: impl FnOnce(&Repository, Progress, CancelToken) -> bonsai_git::Result<()>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        self.queue_network(name.into(), operation, false, cx);
    }

    fn queue_network(
        &mut self,
        name: SharedString,
        operation: impl FnOnce(&Repository, Progress, CancelToken) -> bonsai_git::Result<()>
        + Send
        + 'static,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        let network = NetworkRun {
            progress: Arc::new(Mutex::new(None)),
            cancel: CancelToken::new(),
        };
        let slot = network.progress.clone();
        let progress: Progress = Arc::new(move |update| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(update);
            }
        });
        let cancel = network.cancel.clone();
        self.queue.push_back(PendingOperation {
            name,
            run: Box::new(move |repository| operation(repository, progress, cancel)),
            network: Some(network),
            quiet,
            hints: UndoHints::default(),
            history: UndoRole::Record,
        });
        self.pump(cx);
    }

    /// Fetches every remote in the background when nothing else is running
    /// or queued, so it never delays what the person asked for. Returns
    /// whether the fetch was queued.
    pub fn fetch_in_background(&mut self, cx: &mut Context<Self>) -> bool {
        let has_remotes = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.remotes.is_empty());
        if self.running.is_some() || !self.queue.is_empty() || !has_remotes {
            return false;
        }
        self.queue_network(
            BACKGROUND_FETCH.into(),
            |repository, progress, cancel| {
                repository.fetch(None, true, Some(progress), Some(cancel))
            },
            true,
            cx,
        );
        true
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some(operation) = self.queue.pop_front() else {
            return;
        };
        // Any refresh in flight is now stale.
        self.refresh_generation += 1;
        self.refresh_task = None;
        self.refresh_again = false;
        self.running = Some(operation.name.clone());
        self.network = operation.network;
        self.aborting = operation.hints.aborts;
        if self.network.is_some() {
            // Redraw progress while the operation runs.
            self.progress_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let running = this
                        .update(cx, |this, cx| {
                            cx.notify();
                            this.network.is_some()
                        })
                        .unwrap_or(false);
                    if !running {
                        break;
                    }
                }
            }));
        }
        cx.notify();

        let repository = self.repository.clone();
        let record = matches!(operation.history, UndoRole::Record)
            && !operation.quiet
            && !operation.hints.irreversible;
        let irreversible = operation.hints.irreversible;
        let UndoHints {
            mut backup,
            reset,
            hard_reset_to,
            settles,
            aborts,
            ..
        } = operation.hints;
        let run = operation.run;
        let work = cx.background_spawn(async move {
            let before = if record {
                repository.ref_state().ok()
            } else {
                None
            };
            if let Some(target) = hard_reset_to {
                match repository.files_lost_by_hard_reset(&target) {
                    Ok(files) => backup.extend(files),
                    Err(error) => return (Err(error), repository.snapshot(), None),
                }
            }
            let files = if backup.is_empty() {
                None
            } else {
                match repository.back_up_files(&backup) {
                    Ok(files) => Some(files),
                    // Without a backup the discard would be final.
                    Err(error) => return (Err(error), repository.snapshot(), None),
                }
            };
            // `None` for what can't come back whole. After an error, the
            // abort would lose files for good.
            let saved = match aborts.then(|| repository.save_operation()).transpose() {
                Ok(saved) => saved.flatten(),
                Err(error) => {
                    let error = match error {
                        bonsai_git::Error::Refused(_) => error,
                        error => bonsai_git::Error::Refused(format!(
                            "Nothing was aborted, because Bonsai couldn't save the files that aborting replaces. Aborting in a terminal would lose them.\n\n{error}"
                        )),
                    };
                    return (Err(error), repository.snapshot(), None);
                }
            };
            let result = run(&repository);
            // Files it left as they were need no restoring: an undo would
            // stop over what was changed in them since.
            let files = files.map(|mut files| {
                let mut left = repository.back_up_files(&backup).unwrap_or_default();
                let same: Vec<_> = files
                    .iter()
                    .filter(|file| left.contains(file))
                    .map(|file| file.path.clone())
                    .collect();
                files.retain(|file| !same.contains(&file.path));
                left.retain(|file| !same.contains(&file.path));
                (files, left, settles)
            });
            // Both only read what the operation left, so they go at once.
            let (after, snapshot) = std::thread::scope(|scope| {
                let after = scope.spawn(|| {
                    before.as_ref()?;
                    repository.ref_state().ok()
                });
                let snapshot = repository.snapshot();
                (after.join().unwrap_or_default(), snapshot)
            });
            let states = before.zip(after).map(|states| {
                let resume = saved.and_then(|saved| repository.undo_abort(saved, &states.1));
                (states, files, resume)
            });
            (result, snapshot, states)
        });
        let name = operation.name;
        let quiet = operation.quiet;
        let history = operation.history;
        self.operation_task = Some(cx.spawn(async move |this, cx| {
            let (result, snapshot, states) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.running = None;
                this.network = None;
                this.progress_task = None;
                let undo_abort =
                    std::mem::take(&mut this.aborting) && std::mem::take(&mut this.undo_abort_next);
                let changes_before = this.snapshot.as_ref().map(|s| s.changes.clone());
                this.apply_snapshot(snapshot, cx);
                let changes_after = this.snapshot.as_ref().map(|s| &s.changes);
                let worktree_changed = changes_before.as_ref() != changes_after;
                let aborted = undo_abort
                    && result.is_ok()
                    && states
                        .as_ref()
                        .is_some_and(|(_, _, resume)| resume.is_some());
                let undo = if result.is_ok() && irreversible {
                    // The objects older undo and redo steps name may be gone.
                    this.undo.clear();
                    this.redo.clear();
                    UndoNote::None
                } else if result.is_ok() {
                    this.note_history(&name, history, states, worktree_changed, reset)
                } else {
                    this.restore_history(history);
                    UndoNote::None
                };
                cx.emit(RepositoryEvent::OperationFinished {
                    name,
                    error: result.err().map(|e| e.to_string().into()),
                    quiet,
                    undo,
                });
                if aborted {
                    // Before what is waiting, which can move HEAD.
                    let waiting = std::mem::take(&mut this.queue);
                    this.undo(cx);
                    this.queue.extend(waiting);
                }
                this.pump(cx);
                if this.running.is_none() && std::mem::take(&mut this.refresh_again) {
                    this.refresh(cx);
                }
            });
        }));
    }

    /// Records what a successful operation means for undo and redo.
    fn note_history(
        &mut self,
        name: &str,
        history: UndoRole,
        states: Option<Recorded>,
        worktree_changed: bool,
        reset: Option<ResetMode>,
    ) -> UndoNote {
        match history {
            UndoRole::ReadOnly => UndoNote::None,
            UndoRole::Record => {
                let Some(((before, after), files, resume)) = states else {
                    return UndoNote::None;
                };
                // Refs first: a reset back refuses over changed files, which
                // are written back once it's done.
                let mut steps = plan_undo(&before, &after, worktree_changed, reset);
                steps.extend(resume);
                if let Some((files, expect, settled)) =
                    files.filter(|(files, ..)| !files.is_empty())
                {
                    // The saved files bring back what a new stash took, as
                    // Stash Lines does; popping it as well would apply it
                    // twice, so the stash is just dropped.
                    for step in &mut steps {
                        if let UndoStep::PopStash { oid } = step
                            && let Some((_, message)) =
                                after.stashes.iter().find(|(stash, _)| stash == oid)
                        {
                            *step = UndoStep::DropStash {
                                oid: oid.clone(),
                                message: message.clone(),
                            };
                        }
                    }
                    steps.push(UndoStep::RestoreFiles {
                        files,
                        expect,
                        settled,
                    });
                }
                if steps.is_empty() {
                    return UndoNote::None;
                }
                self.redo.clear();
                self.push_undo(Undo {
                    name: name.to_owned(),
                    steps,
                });
                UndoNote::Undoable
            }
            UndoRole::Undo(_, slot) => match take_progress(&slot).reverse {
                Some(redo) => {
                    self.redo.push(redo);
                    UndoNote::Redoable
                }
                None => UndoNote::None,
            },
            UndoRole::Redo(_, slot) => match take_progress(&slot).reverse {
                Some(undo) => {
                    self.push_undo(undo);
                    UndoNote::Undoable
                }
                None => UndoNote::None,
            },
        }
    }

    /// Puts the steps of an undo or redo that failed back, so they can be
    /// tried again.
    fn restore_history(&mut self, history: UndoRole) {
        match history {
            UndoRole::Record | UndoRole::ReadOnly => {}
            // What did run is in the other list, so that the files it
            // replaced are never out of reach.
            UndoRole::Undo(undo, slot) => {
                let progress = take_progress(&slot);
                if !progress.over {
                    self.undo.push(progress.left.unwrap_or(undo));
                }
                self.redo.extend(progress.reverse);
            }
            UndoRole::Redo(redo, slot) => {
                let progress = take_progress(&slot);
                if !progress.over {
                    self.redo.push(progress.left.unwrap_or(redo));
                }
                self.undo.extend(progress.reverse);
            }
        }
        self.drop_ended_conflicts();
    }

    /// Forgets how to bring back the conflicts of an operation that has
    /// ended, which would also keep older steps from being undone.
    fn drop_ended_conflicts(&mut self) {
        if self.snapshot.as_ref().is_none_or(|s| s.operation.is_some()) {
            return;
        }
        let open = |undo: &Undo| {
            !undo.steps.iter().any(|step| match step {
                UndoStep::RestoreFiles {
                    files,
                    expect,
                    settled: true,
                } => files
                    .iter()
                    .chain(expect)
                    .filter_map(|file| file.conflict.as_ref())
                    .any(FileConflict::in_operation),
                _ => false,
            })
        };
        self.undo.retain(open);
        self.redo.retain(open);
    }

    fn push_undo(&mut self, undo: Undo) {
        self.undo.push(undo);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
    }

    fn apply_snapshot(&mut self, result: bonsai_git::Result<Snapshot>, cx: &mut Context<Self>) {
        self.activity.extend(self.sink.drain());
        match result {
            Ok(snapshot) => {
                self.snapshot_error = None;
                let edited = self.snapshot.as_mut().is_some_and(|before| {
                    std::mem::replace(&mut before.edits, snapshot.edits) != snapshot.edits
                });
                if self.snapshot.as_ref() != Some(&snapshot) {
                    let status_changed = !snapshot.changes.is_empty()
                        && self
                            .snapshot
                            .as_ref()
                            .is_none_or(|before| before.changes != snapshot.changes);
                    self.snapshot = Some(snapshot);
                    self.drop_ended_conflicts();
                    cx.emit(RepositoryEvent::SnapshotChanged);
                    self.note_status_changed(status_changed, cx);
                } else if edited {
                    cx.emit(RepositoryEvent::FilesEdited);
                }
            }
            Err(error) => self.snapshot_error = Some(error.to_string().into()),
        }
        cx.notify();
    }

    /// Records commands run outside an operation, such as reads for a view.
    pub fn record(&mut self, record: CommandRecord, cx: &mut Context<Self>) {
        self.activity.push(record);
        cx.notify();
    }
}

fn take_progress(slot: &Mutex<UndoProgress>) -> UndoProgress {
    slot.lock()
        .map_or_default(|mut slot| std::mem::take(&mut *slot))
}

#[cfg(test)]
mod tests;
