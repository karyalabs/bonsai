//! Undo and redo for Bonsai's own operations (CONTEXT.md: Undo).
//!
//! Bonsai reads a small [`RefState`] before and after each operation, and
//! [`plan_undo`] turns the difference into [`UndoStep`]s that put it back:
//! a commit becomes a soft reset, a switch a switch back, a deleted branch a
//! branch again. Discarded files are hashed into the object database first,
//! so a discard can be undone too. Every step checks that what it changes is
//! still where the operation left it, so an undo never overwrites later work.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    thread,
};

use crate::{
    Error, Oid, Repository, ResetMode, Result,
    file_mode::{is_executable, set_mode_bit},
    path::path_from_bytes,
};

/// How an undo resets HEAD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoReset {
    /// Keeps the index: a commit's changes come back staged.
    Soft,
    /// Resets the index but not the work tree.
    Mixed,
    /// Updates the files that differ, keeping uncommitted changes
    /// (`--keep`), and refuses when they would be overwritten.
    Keep,
}

impl UndoReset {
    fn flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Keep => "--keep",
        }
    }
}

/// Where HEAD points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadRef {
    /// On a branch, by short name; `None` while it has no commits.
    Branch(String, Option<Oid>),
    Detached(Oid),
}

impl HeadRef {
    pub(crate) fn oid(&self) -> Option<&Oid> {
        match self {
            Self::Branch(_, oid) => oid.as_ref(),
            Self::Detached(oid) => Some(oid),
        }
    }

    pub(crate) fn branch(&self) -> Option<&str> {
        match self {
            Self::Branch(name, _) => Some(name),
            Self::Detached(_) => None,
        }
    }

    /// The same place: the same branch, or both detached.
    fn same_place(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Branch(a, _), Self::Branch(b, _)) => a == b,
            (Self::Detached(_), Self::Detached(_)) => true,
            _ => false,
        }
    }
}

/// The refs an operation can change, read cheaply before and after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefState {
    pub head: HeadRef,
    /// Branches and tags, by full name such as `refs/heads/main`.
    pub refs: BTreeMap<String, Oid>,
    /// Stashes, newest first, with their messages.
    pub stashes: Vec<(Oid, String)>,
    /// The newest HEAD reflog message, such as `commit: Fix the parser`.
    pub reflog: Option<String>,
    /// A merge, rebase or other multi-step operation is in progress.
    pub busy: bool,
}

/// A file's contents saved before a discard, or its absence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileBackup {
    /// Relative to the work tree.
    pub path: PathBuf,
    /// The blob holding its bytes; `None` when the file didn't exist.
    pub blob: Option<Oid>,
    pub executable: bool,
    /// It was a symbolic link, and the blob holds where it pointed.
    pub link: bool,
    /// The conflict it was part of, if it was one.
    pub conflict: Option<FileConflict>,
}

impl FileBackup {
    /// Whether both hold the same file, whatever the index says of it.
    pub(crate) fn same_contents(&self, other: &Self) -> bool {
        self.blob.is_some()
            && (&self.path, &self.blob, self.executable, self.link)
                == (&other.path, &other.blob, other.executable, other.link)
    }
}

type Operation = Option<(crate::InProgress, Option<Oid>)>;

/// A conflicted file's entries in the index, and where they belong: a merge
/// that has ended has no use for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileConflict {
    head: Option<Oid>,
    /// What was in progress and the commit being merged or replayed; `None`
    /// for a conflict outside an operation, as `git stash pop` leaves.
    operation: Operation,
    /// Each side, as `git ls-files -u -z` lists them.
    stages: Vec<u8>,
}

impl FileConflict {
    /// Whether it came up in a merge, rebase or other operation that ends.
    #[must_use]
    pub fn in_operation(&self) -> bool {
        self.operation.is_some()
    }
}

/// How far an undo got before it failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UndoProgress {
    /// What is left to do, to try again: the steps that ran would refuse to
    /// run twice.
    pub left: Option<Undo>,
    /// What reverses the steps that ran, when they can be.
    pub reverse: Option<Undo>,
    /// It can't be tried again: the conflict it would bring back is over.
    pub over: bool,
}

/// One change an undo makes. Each names what it expects to find, and
/// refuses to run when the repository has moved on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoStep {
    /// Resets HEAD from `expect` to `target`.
    Reset {
        expect: Oid,
        target: Oid,
        mode: UndoReset,
    },
    /// Switches from one branch, or detached commit, to another.
    Switch { expect: HeadRef, target: HeadRef },
    /// Points a branch or tag at `target`, creating or deleting it.
    SetRef {
        name: String,
        expect: Option<Oid>,
        target: Option<Oid>,
    },
    /// Renames a branch, keeping its upstream and settings.
    Rename { expect: String, target: String },
    /// Puts a dropped stash back on the list.
    RestoreStash { oid: Oid, message: String },
    /// Drops a stash restored by an undo.
    DropStash { oid: Oid, message: String },
    /// Pops the newest stash with its staged state, undoing a stash save.
    PopStash { oid: Oid },
    /// Writes files back as they were before a discard. `expect` is how the
    /// discard left them, to see work saved since; empty when not known.
    RestoreFiles {
        files: Vec<FileBackup>,
        expect: Vec<FileBackup>,
        /// It settled conflicts in them: undo makes them conflicts again,
        /// as long as their merge is open.
        settled: bool,
    },
    /// Puts an aborted merge, rebase or other operation back in progress.
    ResumeOperation {
        saved: Box<crate::SavedOperation>,
        expect: HeadRef,
    },
}

/// The steps that undo one operation, named after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undo {
    /// The operation, such as "Commit" or "Delete branch topic".
    pub name: String,
    pub steps: Vec<UndoStep>,
}

/// The reflog action of amending an earlier commit, which undoes like a
/// commit.
pub(crate) const AMEND_ACTION: &str = "amend earlier commit";

fn is_commit(reflog: Option<&str>) -> bool {
    reflog.is_some_and(|message| {
        message.starts_with("commit: ")
            || message.starts_with("commit (amend): ")
            || message.starts_with(AMEND_ACTION)
    })
}

/// The steps that take the repository from `after` back to `before`, in
/// order. Empty when there is nothing Bonsai can undo, such as a fetch, or
/// when undoing would lose work, such as a stash pop. `reset` names the
/// mode when the operation was a reset, so undoing it restores the index
/// and files the same way.
#[must_use]
pub fn plan_undo(
    before: &RefState,
    after: &RefState,
    worktree_changed: bool,
    reset: Option<ResetMode>,
) -> Vec<UndoStep> {
    if before.busy || after.busy {
        return Vec::new();
    }
    let mut early = Vec::new();
    let mut head = Vec::new();
    let mut late = Vec::new();
    let mut handled: Vec<String> = Vec::new();

    let removed: Vec<(&String, &Oid)> = before
        .refs
        .iter()
        .filter(|(name, _)| name.starts_with("refs/heads/") && !after.refs.contains_key(*name))
        .collect();
    let added: Vec<(&String, &Oid)> = after
        .refs
        .iter()
        .filter(|(name, _)| name.starts_with("refs/heads/") && !before.refs.contains_key(*name))
        .collect();
    let mut renamed = None;
    if let ([(old, old_oid)], [(new, new_oid)]) = (removed.as_slice(), added.as_slice())
        && old_oid == new_oid
    {
        let old = old.trim_start_matches("refs/heads/").to_owned();
        let new = new.trim_start_matches("refs/heads/").to_owned();
        handled.push(format!("refs/heads/{old}"));
        handled.push(format!("refs/heads/{new}"));
        renamed = Some((old.clone(), new.clone()));
        late.push(UndoStep::Rename {
            expect: new,
            target: old,
        });
    }

    let head_renamed = renamed.as_ref().is_some_and(|(old, new)| {
        before.head.branch() == Some(old) && after.head.branch() == Some(new)
    });
    if head_renamed {
        // Renaming the current branch moves HEAD with it.
    } else if before.head.same_place(&after.head) {
        match (before.head.oid(), after.head.oid()) {
            (Some(from), Some(to)) if from != to => {
                if let Some(branch) = after.head.branch() {
                    handled.push(format!("refs/heads/{branch}"));
                }
                let mode = match reset {
                    Some(ResetMode::Soft) => UndoReset::Soft,
                    Some(ResetMode::Mixed) => UndoReset::Mixed,
                    None if is_commit(after.reflog.as_deref()) => UndoReset::Soft,
                    Some(ResetMode::Hard) | None => UndoReset::Keep,
                };
                head.push(UndoStep::Reset {
                    expect: to.clone(),
                    target: from.clone(),
                    mode,
                });
            }
            (None, Some(_)) => return Vec::new(),
            _ => {}
        }
    } else {
        if before.head.oid().is_none() || after.head.oid().is_none() {
            return Vec::new();
        }
        // The branch left behind must be back where it was before switching
        // to it; the one switched to can only change once it's left.
        if let Some(branch) = before.head.branch() {
            let name = format!("refs/heads/{branch}");
            if before.refs.get(&name) != after.refs.get(&name) {
                early.push(set_ref(&name, before, after));
                handled.push(name);
            }
        }
        head.push(UndoStep::Switch {
            expect: after.head.clone(),
            target: before.head.clone(),
        });
    }

    let names: std::collections::BTreeSet<&String> =
        before.refs.keys().chain(after.refs.keys()).collect();
    for name in names {
        if handled.contains(name) || before.refs.get(name) == after.refs.get(name) {
            continue;
        }
        let step = set_ref(name, before, after);
        if after
            .head
            .branch()
            .is_some_and(|b| *name == format!("refs/heads/{b}"))
        {
            late.push(step);
        } else {
            early.push(step);
        }
    }

    let new_stashes: Vec<&(Oid, String)> = after
        .stashes
        .iter()
        .filter(|(oid, _)| !before.stashes.iter().any(|(b, _)| b == oid))
        .collect();
    let gone_stashes: Vec<&(Oid, String)> = before
        .stashes
        .iter()
        .filter(|(oid, _)| !after.stashes.iter().any(|(a, _)| a == oid))
        .collect();
    if !gone_stashes.is_empty() {
        if worktree_changed {
            // A pop: putting the stash back would leave its changes applied too.
            return Vec::new();
        }
        for (oid, message) in gone_stashes.iter().rev() {
            late.push(UndoStep::RestoreStash {
                oid: oid.clone(),
                message: message.clone(),
            });
        }
    }
    match new_stashes.as_slice() {
        [] => {}
        [(oid, _)] if worktree_changed && after.stashes.first().map(|s| &s.0) == Some(oid) => {
            late.push(UndoStep::PopStash { oid: oid.clone() });
        }
        _ => {
            for (oid, message) in new_stashes {
                late.push(UndoStep::DropStash {
                    oid: oid.clone(),
                    message: message.clone(),
                });
            }
        }
    }

    early.extend(head);
    early.extend(late);
    early
}

fn set_ref(name: &str, before: &RefState, after: &RefState) -> UndoStep {
    UndoStep::SetRef {
        name: name.to_owned(),
        expect: after.refs.get(name).cloned(),
        target: before.refs.get(name).cloned(),
    }
}

impl UndoStep {
    /// The step that reverses this one, for redo; `None` when it can't be
    /// reversed exactly. Restored files are backed up when they run.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        Some(match self {
            Self::Reset {
                expect,
                target,
                mode,
            } => Self::Reset {
                expect: target.clone(),
                target: expect.clone(),
                mode: *mode,
            },
            Self::Switch { expect, target } => Self::Switch {
                expect: target.clone(),
                target: expect.clone(),
            },
            Self::SetRef {
                name,
                expect,
                target,
            } => Self::SetRef {
                name: name.clone(),
                expect: target.clone(),
                target: expect.clone(),
            },
            Self::Rename { expect, target } => Self::Rename {
                expect: target.clone(),
                target: expect.clone(),
            },
            Self::RestoreStash { oid, message } => Self::DropStash {
                oid: oid.clone(),
                message: message.clone(),
            },
            Self::DropStash { oid, message } => Self::RestoreStash {
                oid: oid.clone(),
                message: message.clone(),
            },
            Self::PopStash { .. } | Self::RestoreFiles { .. } | Self::ResumeOperation { .. } => {
                return None;
            }
        })
    }
}

impl Repository {
    /// Reads HEAD, branches, tags and stashes.
    pub fn ref_state(&self) -> Result<RefState> {
        // Read at once: this runs before and after every operation.
        let (refs, symbolic, oid, stashes, reflog) = thread::scope(|scope| {
            let refs = scope.spawn(|| {
                self.run_git([
                    "for-each-ref",
                    "--format=%(objectname) %(refname)",
                    "refs/heads",
                    "refs/tags",
                ])
            });
            let read =
                |args: &'static [&'static str]| scope.spawn(move || self.run_git_unchecked(args));
            let symbolic = read(&["symbolic-ref", "-q", "HEAD"]);
            let oid = read(&["rev-parse", "-q", "--verify", "HEAD"]);
            let stashes = read(&["stash", "list", "--format=%H%x00%gs"]);
            let reflog = read(&["reflog", "-1", "--format=%gs"]);
            (
                refs.join().expect("refs thread"),
                symbolic.join().expect("HEAD thread"),
                oid.join().expect("commit thread"),
                stashes.join().expect("stash thread"),
                reflog.join().expect("reflog thread"),
            )
        });
        let refs = refs?
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let (oid, name) = line.split_once(' ')?;
                Some((name.to_owned(), Oid::new(oid)))
            })
            .collect();
        let (symbolic, oid) = (symbolic?, oid?);
        let oid = oid
            .status
            .success()
            .then(|| Oid::new(oid.stdout_lossy().trim()));
        let head = if symbolic.status.success() {
            let name = symbolic.stdout_lossy();
            let name = name.trim();
            HeadRef::Branch(
                name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
                oid,
            )
        } else {
            HeadRef::Detached(oid.ok_or_else(|| Error::Refused("HEAD is unreadable.".into()))?)
        };
        let stashes = stashes?
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let (oid, message) = line.split_once('\0')?;
                Some((Oid::new(oid), message.to_owned()))
            })
            .collect();
        let reflog = reflog?;
        let reflog = reflog
            .status
            .success()
            .then(|| reflog.stdout_lossy().trim().to_owned())
            .filter(|message| !message.is_empty());
        Ok(RefState {
            head,
            refs,
            stashes,
            reflog,
            busy: self.in_progress().is_some(),
        })
    }

    /// Writes a tree naming backed-up blobs, which nothing points to, so
    /// Recover Lost Files can name them once Undo has forgotten them. Best
    /// effort: a backup works without it.
    fn name_backups(&self, paths: &[&PathBuf], blobs: &[Oid]) {
        if paths.len() != blobs.len() {
            return;
        }
        let index = self
            .git_dir()
            .join(crate::rebase::scratch_name("bonsai-backup-index"));
        let mut info = Vec::new();
        for (path, blob) in paths.iter().zip(blobs) {
            info.extend_from_slice(format!("100644 {blob}\t").as_bytes());
            info.extend_from_slice(path.as_os_str().as_encoded_bytes());
            info.push(0);
        }
        let git = self.git().without_log();
        let with_index = |args: &[&str]| {
            let mut full = vec!["-c", "core.splitIndex=false"];
            full.extend_from_slice(args);
            git.command(full)
                .cwd(self.root())
                .env("GIT_INDEX_FILE", index.as_os_str())
        };
        if git
            .run(&with_index(&["update-index", "-z", "--add", "--index-info"]).stdin(info))
            .is_ok()
        {
            let _ = git.run(&with_index(&["write-tree"]));
        }
        let _ = std::fs::remove_file(&index);
    }

    /// Saves the work tree contents of `paths` (files, or folders of them)
    /// as blobs, so [`UndoStep::RestoreFiles`] can write them back. A path
    /// that doesn't exist is recorded as absent.
    pub fn back_up_files(&self, paths: &[PathBuf]) -> Result<Vec<FileBackup>> {
        let root = self.root().to_path_buf();
        let mut files = Vec::new();
        for path in paths {
            collect_files(&root, path, &mut files);
        }
        files.sort();
        files.dedup();
        let existing: Vec<&PathBuf> = files
            .iter()
            .filter(|path| {
                root.join(path)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
            })
            .collect();
        let mut links = Vec::new();
        for path in &files {
            let full = root.join(path);
            if full.symlink_metadata().is_ok_and(|m| m.is_symlink())
                && let Ok(target) = std::fs::read_link(&full)
            {
                let target = target.into_os_string().into_encoded_bytes();
                let blob = self.git().run(
                    &self
                        .git()
                        .command(["hash-object", "-w", "--stdin"])
                        .cwd(&root)
                        .stdin(target),
                )?;
                links.push((path.clone(), Oid::new(blob.stdout_lossy().trim())));
            }
        }
        let conflicts = self.conflicts_of(&files)?;
        // Git reads a list of names line by line, and one in quotes as
        // escaped: those go one at a time.
        let (odd, plain): (Vec<&PathBuf>, Vec<&PathBuf>) = existing.iter().partition(|path| {
            let name = path.as_os_str().as_encoded_bytes();
            name.starts_with(b"\"") || name.contains(&b'\n') || name.contains(&b'\r')
        });
        let mut blobs: HashMap<&PathBuf, Oid> = HashMap::new();
        for path in odd {
            let mut args: Vec<std::ffi::OsString> = ["hash-object", "-w", "--no-filters", "--"]
                .map(Into::into)
                .into();
            args.push(path.into());
            let blob = self.git().run(&self.git().command(args).cwd(&root))?;
            blobs.insert(path, Oid::new(blob.stdout_lossy().trim()));
        }
        if !plain.is_empty() {
            let mut stdin = Vec::new();
            for path in &plain {
                stdin.extend_from_slice(path.as_os_str().as_encoded_bytes());
                stdin.push(b'\n');
            }
            let output = self.git().run(
                &self
                    .git()
                    .command(["hash-object", "-w", "--no-filters", "--stdin-paths"])
                    .cwd(&root)
                    .stdin(stdin),
            )?;
            let named = output.stdout_lossy();
            let named = named.lines().map(|line| Oid::new(line.trim()));
            blobs.extend(plain.into_iter().zip(named));
        }
        if !existing.is_empty() {
            let blobs: Vec<Oid> = existing.iter().map(|path| blobs[path].clone()).collect();
            self.name_backups(&existing, &blobs);
        }
        let blobs: HashMap<PathBuf, Oid> = blobs
            .into_iter()
            .map(|(path, oid)| (path.clone(), oid))
            .collect();
        let conflicts: HashMap<PathBuf, FileConflict> = conflicts.into_iter().collect();
        Ok(files
            .into_iter()
            .map(|path| {
                let full = root.join(&path);
                let metadata = full
                    .symlink_metadata()
                    .ok()
                    .filter(std::fs::Metadata::is_file);
                let link = links.iter().find(|(link, _)| *link == path);
                let blob = metadata.as_ref().and_then(|_| blobs.get(&path).cloned());
                FileBackup {
                    executable: metadata.as_ref().is_some_and(is_executable),
                    link: link.is_some(),
                    conflict: conflicts.get(&path).cloned(),
                    blob: blob.or_else(|| link.map(|(_, oid)| oid.clone())),
                    path,
                }
            })
            .collect())
    }

    /// Runs `undo`'s steps, after checking that each finds the repository
    /// as the operation left it. Returns the undo that reverses it, for
    /// redo, when every step can be reversed.
    pub fn apply_undo(&self, undo: &Undo) -> Result<Option<Undo>> {
        self.apply_undo_noting(undo, &mut UndoProgress::default())
    }

    /// The conflicts among `files`.
    fn conflicts_of(&self, files: &[PathBuf]) -> Result<Vec<(PathBuf, FileConflict)>> {
        let listed = self.run_git(["ls-files", "-u", "-z"])?;
        if listed.stdout.is_empty() {
            return Ok(Vec::new());
        }
        let (head, operation) = self.conflict_place()?;
        let files: HashSet<&PathBuf> = files.iter().collect();
        let mut conflicts: Vec<(PathBuf, FileConflict)> = Vec::new();
        for entry in listed.stdout.split_inclusive(|byte| *byte == 0) {
            let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let path = path_from_bytes(&entry[tab + 1..entry.len() - 1]);
            if !files.contains(&path) {
                continue;
            }
            if let Some((last, conflict)) = conflicts.last_mut()
                && *last == path
            {
                conflict.stages.extend_from_slice(entry);
            } else {
                conflicts.push((
                    path,
                    FileConflict {
                        head: head.clone(),
                        operation: operation.clone(),
                        stages: entry.to_vec(),
                    },
                ));
            }
        }
        Ok(conflicts)
    }

    /// The commit checked out, and what is being merged or replayed on it.
    fn conflict_place(&self) -> Result<(Option<Oid>, Operation)> {
        use crate::InProgress::{ApplyMailbox, Bisect, CherryPick, Merge, Rebase, Revert};
        let read = |name: &str| -> Result<Option<Oid>> {
            let output = self.run_git_unchecked(["rev-parse", "-q", "--verify", name])?;
            let oid = output.stdout_lossy().trim().to_owned();
            Ok((!oid.is_empty()).then(|| Oid::new(&oid)))
        };
        // Git leaves `REBASE_HEAD` behind when a rebase is done.
        let operation = match self.in_progress() {
            None | Some(Bisect) => None,
            Some(operation) => {
                let name = match operation {
                    Merge => "MERGE_HEAD",
                    Rebase => "REBASE_HEAD",
                    CherryPick => "CHERRY_PICK_HEAD",
                    Revert => "REVERT_HEAD",
                    ApplyMailbox | Bisect => "HEAD",
                };
                Some((operation, read(name)?))
            }
        };
        Ok((read("HEAD")?, operation))
    }

    /// [`Self::apply_undo`], saying in `progress` after an error what is left
    /// to do and how to reverse what was done.
    ///
    /// # Errors
    /// As [`Self::apply_undo`].
    pub fn apply_undo_noting(
        &self,
        undo: &Undo,
        progress: &mut UndoProgress,
    ) -> Result<Option<Undo>> {
        let state = self.ref_state()?;
        // Files alone can come back in the middle of a merge: that's when a
        // discarded resolution is wanted.
        let only_files = undo
            .steps
            .iter()
            .all(|step| matches!(step, UndoStep::RestoreFiles { .. }));
        if state.busy && !only_files {
            return Err(Error::Refused(
                "Finish the operation in progress before undoing.".into(),
            ));
        }
        for step in &undo.steps {
            if let UndoStep::RestoreFiles {
                files,
                expect,
                settled: true,
            } = step
                && let Err(error) = self.check_conflicts_open(files, expect)
            {
                progress.over = matches!(error, Error::Refused(_));
                return Err(error);
            }
        }
        self.check_undo(&undo.steps, &state)?;
        let named = |mut steps: Vec<UndoStep>| -> Undo {
            self.expect_as_now(&mut steps);
            Undo {
                name: undo.name.clone(),
                steps,
            }
        };
        let mut redo = Some(Vec::new());
        for (done, step) in undo.steps.iter().enumerate() {
            let saved = match step {
                UndoStep::RestoreFiles { files, .. } => {
                    let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
                    Some((self.back_up_files(&paths)?, paths))
                }
                _ => None,
            };
            match self.apply_step(step) {
                Ok(inverse) => match (&mut redo, inverse) {
                    (Some(steps), Some(inverse)) => steps.push(inverse),
                    _ => redo = None,
                },
                Err(error) => {
                    // Some of the files may have been written.
                    let mut reverse = redo.unwrap_or_default();
                    if let Some((files, paths)) = saved
                        && self.back_up_files(&paths).ok().as_ref() != Some(&files)
                    {
                        reverse.push(UndoStep::RestoreFiles {
                            files,
                            expect: Vec::new(),
                            settled: matches!(step, UndoStep::RestoreFiles { settled: true, .. }),
                        });
                    }
                    if done > 0 || !reverse.is_empty() {
                        reverse.reverse();
                        progress.left = Some(named(undo.steps[done..].to_vec()));
                        progress.reverse = (!reverse.is_empty()).then(|| named(reverse));
                    }
                    return Err(error);
                }
            }
        }
        Ok(redo.map(|mut steps| {
            steps.reverse();
            named(steps)
        }))
    }

    /// Takes the files as they are now for how the operation left them: a
    /// reset among the steps changes files that another step saved.
    fn expect_as_now(&self, steps: &mut [UndoStep]) {
        for step in steps {
            if let UndoStep::RestoreFiles { files, expect, .. } = step {
                let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
                if let Ok(now) = self.back_up_files(&paths) {
                    *expect = now;
                }
            }
        }
    }

    /// Checks the steps that read state up front, so nothing runs when the
    /// repository has moved on.
    fn check_undo(&self, steps: &[UndoStep], state: &RefState) -> Result<()> {
        let moved = |what: &str| {
            Err(Error::Refused(format!(
                "Bonsai can't undo this because {what} has changed since."
            )))
        };
        for step in steps {
            if let UndoStep::RestoreFiles { files, expect, .. } = step {
                self.check_unedited(files, expect)?;
            }
            // Git's own plumbing would move a branch under another
            // worktree that has it checked out. The one checked out here is
            // left by an earlier step.
            if let UndoStep::SetRef {
                name,
                expect: Some(_),
                ..
            } = step
                && let Some(branch) = name.strip_prefix("refs/heads/")
                && state.head.branch() != Some(branch)
                && let Some(place) = self.branch_in_use(name)?
            {
                return Err(Error::Refused(format!(
                    "Bonsai can't undo this because {branch} is {place}."
                )));
            }
            if let UndoStep::ResumeOperation { saved, expect } = step {
                self.check_resume(saved, expect, state)?;
            }
            match step {
                UndoStep::Reset { expect, .. } if state.head.oid() != Some(expect) => {
                    return moved("HEAD");
                }
                UndoStep::Switch { expect, .. } if &state.head != expect => {
                    return moved("the checked-out branch");
                }
                UndoStep::SetRef { name, expect, .. }
                    if state.refs.get(name) != expect.as_ref() =>
                {
                    return moved(short_ref(name));
                }
                UndoStep::Rename { expect, target }
                    if !state.refs.contains_key(&format!("refs/heads/{expect}"))
                        || state.refs.contains_key(&format!("refs/heads/{target}")) =>
                {
                    return moved(&format!("branch {expect}"));
                }
                UndoStep::PopStash { oid } if state.stashes.first().map(|s| &s.0) != Some(oid) => {
                    return moved("the stash list");
                }
                UndoStep::DropStash { oid, .. }
                    if !state.stashes.iter().any(|(stash, _)| stash == oid) =>
                {
                    return moved("the stash list");
                }
                _ => {}
            }
        }
        // A step that changes the files can make room for these, so they
        // are looked at when their turn comes then.
        let files_change = steps.iter().any(|step| {
            matches!(
                step,
                UndoStep::Switch { .. } | UndoStep::Reset { .. } | UndoStep::PopStash { .. }
            )
        });
        for step in steps {
            if let UndoStep::RestoreFiles { files, .. } = step
                && !files_change
            {
                self.check_restore(files)?;
            }
        }
        Ok(())
    }

    fn apply_step(&self, step: &UndoStep) -> Result<Option<UndoStep>> {
        match step {
            UndoStep::Reset { target, mode, .. } => {
                // Files written back a moment ago look changed to Git until
                // it reads them, and it refuses to reset over those.
                self.run_git_unchecked(["update-index", "-q", "--refresh"])?;
                self.run_git(["reset", "-q", mode.flag(), target.as_str()])?;
            }
            UndoStep::Switch { target, .. } => match target {
                HeadRef::Branch(name, _) => {
                    self.run_git(["checkout", "-q", name.as_str(), "--"])?;
                }
                HeadRef::Detached(oid) => {
                    self.run_git(["checkout", "-q", "--detach", oid.as_str(), "--"])?;
                }
            },
            UndoStep::SetRef {
                name,
                expect,
                target,
            } => {
                let zero = "0".repeat(
                    expect
                        .as_ref()
                        .or(target.as_ref())
                        .map_or(40, |oid| oid.as_str().len()),
                );
                let old = expect.as_ref().map_or(zero.as_str(), Oid::as_str);
                match target {
                    Some(target) => {
                        self.run_git(["update-ref", name.as_str(), target.as_str(), old])?;
                    }
                    None => {
                        self.run_git(["update-ref", "-d", name.as_str(), old])?;
                    }
                }
            }
            UndoStep::Rename { expect, target } => {
                self.run_git(["branch", "-m", expect.as_str(), target.as_str()])?;
                let _ = self.move_series(expect.as_str(), target.as_str());
            }
            UndoStep::RestoreStash { oid, message } => {
                self.run_git(["stash", "store", "-m", message.as_str(), oid.as_str()])?;
            }
            UndoStep::DropStash { oid, .. } => {
                let index = self
                    .ref_state()?
                    .stashes
                    .iter()
                    .position(|(stash, _)| stash == oid)
                    .ok_or_else(|| Error::Refused("The stash is gone.".into()))?;
                self.stash_drop(index, oid)?;
            }
            // Abort is what reverses it.
            UndoStep::ResumeOperation { saved, expect } => {
                self.resume_operation(saved, expect)?;
                return Ok(None);
            }
            UndoStep::PopStash { oid } => {
                self.stash_ref(0, oid)?;
                self.run_git(["stash", "pop", "-q", "--index", "stash@{0}"])?;
            }
            UndoStep::RestoreFiles {
                files,
                expect,
                settled,
            } => {
                let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
                let current = self.back_up_files(&paths)?;
                // Before the first is written, so a refusal changes nothing.
                self.check_restore(files)?;
                for file in files {
                    self.restore_file(file)?;
                }
                if *settled {
                    self.restore_conflicts(files, expect)?;
                }
                return Ok(Some(UndoStep::RestoreFiles {
                    files: current,
                    expect: files.clone(),
                    settled: *settled,
                }));
            }
        }
        Ok(step.inverse())
    }

    /// Refuses to bring back a conflict, or settle one again, once the merge
    /// it was part of has ended: its markers would land in a finished file.
    fn check_conflicts_open(&self, files: &[FileBackup], expect: &[FileBackup]) -> Result<()> {
        let mut place = None;
        for (file, conflict) in files
            .iter()
            .chain(expect)
            .filter_map(|file| Some((file, file.conflict.as_ref()?)))
        {
            let (head, operation) = match &mut place {
                Some(place) => place,
                none => none.insert(self.conflict_place()?),
            };
            if *head != conflict.head || *operation != conflict.operation {
                return Err(Error::Refused(format!(
                    "The conflict in {} is over, so undoing would put its markers back into a finished file.",
                    file.path.display()
                )));
            }
        }
        Ok(())
    }

    /// Lists files that were conflicts as conflicts again, or as resolved
    /// again on redo.
    fn restore_conflicts(&self, files: &[FileBackup], expect: &[FileBackup]) -> Result<()> {
        for file in files {
            let left = expect.iter().find(|left| left.path == file.path);
            match (&file.conflict, left.and_then(|left| left.conflict.as_ref())) {
                (Some(conflict), None) => {
                    let zero = "0".repeat(conflict.head.as_ref().map_or(40, |h| h.as_str().len()));
                    let mut entries = format!("0 {zero}\t").into_bytes();
                    entries.extend_from_slice(file.path.to_string_lossy().as_bytes());
                    entries.push(0);
                    entries.extend_from_slice(&conflict.stages);
                    self.git().run(
                        &self
                            .git()
                            .command(["update-index", "-z", "--index-info"])
                            .cwd(self.root())
                            .stdin(entries),
                    )?;
                }
                (None, Some(_)) => self.stage(std::slice::from_ref(&file.path))?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Refuses when one of `files` holds something other than what the
    /// operation left there, which is later work. One that isn't there has
    /// nothing to lose.
    fn check_unedited(&self, files: &[FileBackup], expect: &[FileBackup]) -> Result<()> {
        if expect.is_empty() {
            return Ok(());
        }
        let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
        for now in self.back_up_files(&paths)? {
            let blob_in = |list: &[FileBackup]| {
                list.iter()
                    .find(|file| file.path == now.path)
                    .and_then(|file| file.blob.clone())
            };
            if now.blob.is_some()
                && files.iter().any(|file| file.path == now.path)
                && now.blob != blob_in(expect)
                && now.blob != blob_in(files)
            {
                return Err(Error::Refused(format!(
                    "{0} was edited since, and undoing would replace it. Move {0} away, then undo again.",
                    now.path.display()
                )));
            }
        }
        Ok(())
    }

    /// Files a hard reset to `target` would change or replace that hold
    /// something Git has no copy of: those that differ from the last commit
    /// and untracked or ignored ones where `target` has a file. Read from
    /// Git now, as what's on screen can be behind.
    ///
    /// # Errors
    /// When Git can't compare them; resetting then would lose them.
    pub fn files_lost_by_hard_reset(&self, target: &str) -> Result<Vec<PathBuf>> {
        let list = |args: &[&str]| -> Result<Vec<PathBuf>> {
            let mut full = vec!["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"];
            full.push("--ignore-submodules=dirty");
            full.extend_from_slice(args);
            let output = self.run_git(full)?;
            Ok(output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .map(path_from_bytes)
                .collect())
        };
        // Against the index and then the commit, for a file that is back to
        // one of them but not the other.
        let mut files = list(&["--"])?;
        files.extend(list(&["--cached", "--"])?);
        let root = self.root();
        // A reset leaves what is inside a submodule alone.
        files.retain(|path| !self.is_checked_out_submodule(path));
        for path in list(&["--cached", "--diff-filter=D", target, "--"])? {
            if let Some((blocker, _)) = self.blocked_by(&path) {
                files.push(blocker);
            } else if root.join(&path).symlink_metadata().is_ok() {
                files.push(path);
            }
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Whether `path` is a folder with a repository of its own.
    #[must_use]
    pub fn is_checked_out_submodule(&self, path: &Path) -> bool {
        let full = self.root().join(path);
        // Not through a link, which Git takes for a file.
        full.symlink_metadata().is_ok_and(|m| m.is_dir()) && full.join(".git").exists()
    }

    /// Refuses when one of `files` can't be written back, so that none is.
    fn check_restore(&self, files: &[FileBackup]) -> Result<()> {
        for file in files {
            // One that didn't exist isn't there either when its folder is
            // gone.
            if file.blob.is_some() || self.blocked_by(&file.path).is_none() {
                self.refuse_blocked_path(&file.path)?;
            }
        }
        let mut stdin = String::new();
        for blob in files.iter().filter_map(|file| file.blob.as_ref()) {
            stdin.push_str(blob.as_str());
            stdin.push('\n');
        }
        if stdin.is_empty() {
            return Ok(());
        }
        let git = self.git();
        let found = git.run(
            &git.command(["cat-file", "--batch-check"])
                .cwd(self.root())
                .stdin(stdin),
        )?;
        if found
            .stdout_lossy()
            .lines()
            .any(|line| line.ends_with(" missing"))
        {
            return Err(Error::Refused(
                "Bonsai can't undo this because its copy of a file is gone.".into(),
            ));
        }
        Ok(())
    }

    /// Refuses a path that is a folder now, or is inside something that
    /// isn't one. Inside a link, writing can lead out of the work tree.
    fn refuse_blocked_path(&self, path: &Path) -> Result<()> {
        if self
            .root()
            .join(path)
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
        {
            return Err(Error::Refused(format!(
                "{0} is a folder now, so the file can't be put back. Move the folder {0} away, then undo again.",
                path.display()
            )));
        }
        self.refuse_inside_other(path, "undo again")
    }

    /// What stands where a folder of `path` should be, a file or a link,
    /// and whether it is a link.
    pub(crate) fn blocked_by(&self, path: &Path) -> Option<(PathBuf, bool)> {
        let mut folder = self.root().to_path_buf();
        for part in path.parent().into_iter().flat_map(Path::components) {
            folder.push(part);
            let metadata = folder.symlink_metadata().ok()?;
            if !metadata.is_dir() {
                let shown = folder.strip_prefix(self.root()).unwrap_or(&folder);
                return Some((shown.to_path_buf(), metadata.is_symlink()));
            }
        }
        None
    }

    /// Refuses a path inside something that isn't a folder now. `then` is
    /// what to do once that is out of the way.
    pub(crate) fn refuse_inside_other(&self, path: &Path, then: &str) -> Result<()> {
        let Some((blocker, link)) = self.blocked_by(path) else {
            return Ok(());
        };
        let (shown, path) = (blocker.display(), path.display());
        Err(Error::Refused(if link {
            format!(
                "{shown} is a link now, so {path} can't be put back inside it. Delete the link {shown}, then {then}."
            )
        } else {
            format!(
                "{shown} is a file now, so {path} can't be put back inside it. Move the file {shown} away, then {then}."
            )
        }))
    }

    fn restore_file(&self, file: &FileBackup) -> Result<()> {
        if let Some(blob) = &file.blob {
            let bytes = self.run_git(["cat-file", "blob", blob.as_str()])?.stdout;
            return self.write_restored(file, &bytes);
        }
        let full = self.root().join(&file.path);
        if self.blocked_by(&file.path).is_some() {
            return Ok(());
        }
        match std::fs::remove_file(&full) {
            Err(source) if source.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::Io { path: full, source })
            }
            _ => Ok(()),
        }
    }

    /// Writes `bytes` to `file`'s path, as the kind of file it was.
    pub(crate) fn write_restored(&self, file: &FileBackup, bytes: &[u8]) -> Result<()> {
        let full = self.root().join(&file.path);
        let io = |source| Error::Io {
            path: full.clone(),
            source,
        };
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        #[cfg(unix)]
        if file.link {
            if full.symlink_metadata().is_ok() {
                std::fs::remove_file(&full).map_err(io)?;
            }
            let target: std::ffi::OsString =
                std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec());
            return std::os::unix::fs::symlink(target, &full).map_err(io);
        }
        // The file takes a link's place, rather than its target's.
        if full.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            std::fs::remove_file(&full).map_err(io)?;
        }
        std::fs::write(&full, bytes).map_err(io)?;
        set_mode_bit(&full, file.executable).map_err(io)?;
        Ok(())
    }
}

fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(name)
}

fn collect_files(root: &Path, path: &Path, out: &mut Vec<PathBuf>) {
    let full = root.join(path);
    match full.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {
            if path.file_name().is_some_and(|name| name == ".git") {
                return;
            }
            let Ok(entries) = std::fs::read_dir(&full) else {
                return;
            };
            for entry in entries.flatten() {
                collect_files(root, &path.join(entry.file_name()), out);
            }
        }
        Ok(metadata) if metadata.is_file() || metadata.is_symlink() => {
            out.push(path.to_path_buf());
        }
        // A socket or pipe has nothing to save; a missing path is recorded
        // as absent.
        Ok(_) => {}
        Err(_) => out.push(path.to_path_buf()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(c: char) -> Oid {
        Oid::new(c.to_string().repeat(40))
    }

    fn state(head: HeadRef, refs: &[(&str, char)]) -> RefState {
        RefState {
            head,
            refs: refs
                .iter()
                .map(|(name, c)| ((*name).to_owned(), oid(*c)))
                .collect(),
            stashes: Vec::new(),
            reflog: None,
            busy: false,
        }
    }

    fn on(branch: &str, c: char) -> HeadRef {
        HeadRef::Branch(branch.into(), Some(oid(c)))
    }

    #[test]
    fn a_commit_undoes_with_a_soft_reset() {
        let before = state(on("main", 'a'), &[("refs/heads/main", 'a')]);
        let mut after = state(on("main", 'b'), &[("refs/heads/main", 'b')]);
        after.reflog = Some("commit: Fix it".into());
        assert_eq!(
            plan_undo(&before, &after, true, None),
            [UndoStep::Reset {
                expect: oid('b'),
                target: oid('a'),
                mode: UndoReset::Soft
            }]
        );
        after.reflog = Some("pull: Fast-forward".into());
        assert_eq!(
            plan_undo(&before, &after, true, None),
            [UndoStep::Reset {
                expect: oid('b'),
                target: oid('a'),
                mode: UndoReset::Keep
            }]
        );
        assert_eq!(
            plan_undo(&before, &after, true, Some(ResetMode::Mixed)),
            [UndoStep::Reset {
                expect: oid('b'),
                target: oid('a'),
                mode: UndoReset::Mixed
            }]
        );
    }

    #[test]
    fn creating_and_switching_switches_back_then_deletes() {
        let before = state(on("main", 'a'), &[("refs/heads/main", 'a')]);
        let after = state(
            on("topic", 'a'),
            &[("refs/heads/main", 'a'), ("refs/heads/topic", 'a')],
        );
        assert_eq!(
            plan_undo(&before, &after, false, None),
            [
                UndoStep::Switch {
                    expect: on("topic", 'a'),
                    target: on("main", 'a'),
                },
                UndoStep::SetRef {
                    name: "refs/heads/topic".into(),
                    expect: Some(oid('a')),
                    target: None,
                },
            ]
        );
    }

    #[test]
    fn a_rename_renames_back() {
        let before = state(on("main", 'a'), &[("refs/heads/main", 'a')]);
        let after = state(on("trunk", 'a'), &[("refs/heads/trunk", 'a')]);
        assert_eq!(
            plan_undo(&before, &after, false, None),
            [UndoStep::Rename {
                expect: "trunk".into(),
                target: "main".into()
            }]
        );
    }

    #[test]
    fn deleted_tags_come_back_and_fetches_change_nothing() {
        let before = state(on("main", 'a'), &[("refs/tags/v1", 't')]);
        let after = state(on("main", 'a'), &[]);
        assert_eq!(
            plan_undo(&before, &after, false, None),
            [UndoStep::SetRef {
                name: "refs/tags/v1".into(),
                expect: None,
                target: Some(oid('t')),
            }]
        );
        assert_eq!(plan_undo(&before, &before, false, None), []);
    }

    #[test]
    fn stashes_drop_and_save_but_pops_and_busy_states_dont_undo() {
        let mut before = state(on("main", 'a'), &[]);
        before.stashes = vec![(oid('s'), "On main: wip".into())];
        let after = state(on("main", 'a'), &[]);
        assert_eq!(
            plan_undo(&before, &after, false, None),
            [UndoStep::RestoreStash {
                oid: oid('s'),
                message: "On main: wip".into()
            }]
        );
        assert_eq!(plan_undo(&before, &after, true, None), []);
        assert_eq!(
            plan_undo(&after, &before, true, None),
            [UndoStep::PopStash { oid: oid('s') }]
        );
        let mut busy = after.clone();
        busy.busy = true;
        assert_eq!(plan_undo(&before, &busy, false, None), []);
    }

    #[test]
    fn steps_reverse_for_redo() {
        let step = UndoStep::Switch {
            expect: on("topic", 'a'),
            target: on("main", 'a'),
        };
        assert_eq!(step.inverse().unwrap().inverse().unwrap(), step);
        assert_eq!(UndoStep::PopStash { oid: oid('s') }.inverse(), None);
    }
}
