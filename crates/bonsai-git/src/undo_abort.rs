//! Undoing Abort: the merge, cherry-pick, revert or rebase it ended comes
//! back as it was, conflicts and resolutions included.
//!
//! It comes back whole or not at all. The files in the way are set aside
//! rather than written over, and Git works on a copy of the index that
//! takes the real one's place at the very end, so that taking everything
//! back needs no help from Git.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use crate::{
    Error, FileBackup, InProgress, Oid, Repository, Result,
    path::path_from_bytes,
    rebase::scratch_name,
    undo::{HeadRef, RefState, UndoStep},
};

/// Files in the Git folder that say what is in progress. `MERGE_HEAD` is
/// last, so that nothing looks in progress before the rest is there.
const STATE_FILES: [&str; 3] = ["MERGE_MODE", "MERGE_MSG", "MERGE_HEAD"];
/// Folders with the steps of a sequence.
const STATE_FOLDERS: [&str; 2] = ["sequencer", "rebase-merge"];
/// Objects Git keeps as references, which needn't be files.
const STATE_REFS: [&str; 4] = [
    "AUTO_MERGE",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];
/// The mode of a submodule in a tree or the index.
const SUBMODULE: &str = "160000";

/// An operation in progress, saved before it was aborted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedOperation {
    /// What was checked out while it was in progress.
    head: HeadRef,
    /// A tree of that commit and what the operation staged, without
    /// `files`, for Git to check out.
    tree: Oid,
    /// The files Git can't check out again, as they were on disk.
    files: Vec<FileBackup>,
    /// Input for `git update-index --index-info` for the index entries
    /// `tree` doesn't have, each side of a conflict included.
    entries: Vec<u8>,
    /// Files that were only announced with `git add --intent-to-add`, each
    /// name followed by a NUL.
    announced: Vec<u8>,
    /// Paths in the Git folder and what they held.
    state: Vec<(PathBuf, Vec<u8>)>,
    refs: Vec<(String, Oid)>,
    /// The files the undo replaces, and how the abort left them.
    left: Vec<(PathBuf, Option<Stamp>)>,
}

/// What changes whenever a file is written, but not when it is moved away
/// and back: its size, inode and time.
type Stamp = (u64, u64, i64, i64);

#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt as _;
    let file = path.symlink_metadata().ok()?;
    Some((file.len(), file.ino(), file.mtime(), file.mtime_nsec()))
}

#[cfg(not(unix))]
fn stamp(path: &Path) -> Option<Stamp> {
    let file = path.symlink_metadata().ok()?;
    let written = file
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let seconds = i64::try_from(written.as_secs()).ok()?;
    Some((file.len(), 0, seconds, i64::from(written.subsec_nanos())))
}

impl Repository {
    /// Saves the operation in progress, to bring back when its abort is
    /// undone with [`UndoStep::ResumeOperation`]. `None` when it couldn't
    /// come back whole: a bisect or patches being applied, set aside
    /// changes, a rebase that runs commands or remakes merges, a sparse
    /// checkout, or files Git was told not to look at. The files an abort
    /// would throw away are saved all the same, for Recover Lost Files.
    ///
    /// # Errors
    /// When Git can't read or store the files, or the abort would delete
    /// what can't be stored, as in a repository inside this one. Aborting
    /// then would lose them.
    pub fn save_operation(&self) -> Result<Option<SavedOperation>> {
        let Some(operation) = self.in_progress().filter(|o| *o != InProgress::Bisect) else {
            return Ok(None);
        };
        let head = self.ref_state()?.head;
        let Some(commit) = head.oid().cloned() else {
            return Ok(None);
        };
        let staged = |args: &[&str]| self.differing_paths(&[&["--cached"], args].concat());
        let mut paths = staged(&[commit.as_str()])?;
        // A rebase's abort, or that of patches, is a hard reset: edits that
        // aren't staged go too.
        let hard = matches!(operation, InProgress::Rebase | InProgress::ApplyMailbox);
        let target = self.abort_target(operation)?;
        if let Some(target) = &target {
            // Git writes all of these. Looking for edits among them isn't
            // enough, as line endings or a filter can hide one.
            paths.extend(self.differing_paths(&[commit.as_str(), target.as_str()])?);
        }
        if hard {
            let target = target.as_ref().unwrap_or(&commit);
            paths.extend(self.files_lost_by_hard_reset(target.as_str())?);
            // Written since Git last looked: a hard reset does these too.
            let written =
                self.run_git(["diff-files", "--name-only", "-z", "--ignore-submodules=all"])?;
            paths.extend(split(&written.stdout).map(path_from_bytes));
        }

        let index = self.run_git(["ls-files", "-s", "-z"])?.stdout;
        let committed = self
            .run_git(["ls-tree", "-r", "-z", commit.as_str()])?
            .stdout;
        // Where a submodule is checked out is left alone, so its entry goes
        // straight to the index, unless Git has its folder to make.
        let submodules_in = |list: &[u8]| -> BTreeSet<PathBuf> {
            entries_of(list)
                .filter(|(_, entry)| entry.starts_with(SUBMODULE.as_bytes()))
                .map(|(path, _)| path)
                .collect()
        };
        let known = submodules_in(&committed);
        let links = &known | &submodules_in(&index);
        let back_to = target.as_ref().unwrap_or(&commit);
        let replaced = self.run_git(["ls-tree", "-r", "-z", back_to.as_str()])?;
        let replaced = replaced.stdout;
        self.refuse_lost_folders(&replaced, &links, (!hard).then_some(&paths))?;
        // Where a submodule takes the place of a file or the other way
        // around, or something else is in its folder's place.
        let file_in = |list: &[u8]| {
            entries_of(list)
                .any(|(path, e)| links.contains(&path) && !e.starts_with(SUBMODULE.as_bytes()))
        };
        let in_its_place: Vec<PathBuf> = links
            .iter()
            .filter(|path| paths.contains(*path) && self.blocked_by(path).is_none())
            .filter(|path| {
                let full = self.root().join(path);
                full.symlink_metadata().is_ok_and(|m| !m.is_dir())
            })
            .cloned()
            .collect();
        let mixed = !in_its_place.is_empty()
            || [&committed, &index, &replaced]
                .into_iter()
                .any(|list| file_in(list))
            || entries_of(&replaced).any(|(path, e)| {
                e.starts_with(SUBMODULE.as_bytes())
                    && paths.contains(&path)
                    && !links.contains(&path)
                    && self.root().join(&path).symlink_metadata().is_ok()
                    && !self.is_checked_out_submodule(&path)
            });
        let flagged = if hard {
            self.edited_behind_a_flag()?
        } else {
            BTreeSet::new()
        };
        paths.extend(flagged);
        let mut submodules = links;
        submodules.extend(
            paths
                .iter()
                .filter(|path| self.is_checked_out_submodule(path))
                .cloned(),
        );
        let large = self.unchanged_lfs_files(&paths, &index)?;
        let mut own = &(&paths - &submodules) - &large;
        // A link or file that took a folder's place, instead of what was in
        // the folder.
        let blockers: Vec<PathBuf> = own
            .iter()
            .filter_map(|path| Some(self.blocked_by(path)?.0))
            .collect();
        own.extend(blockers);
        let on_disk: Vec<PathBuf> = own
            .iter()
            .filter(|path| self.blocked_by(path).is_none())
            .cloned()
            .chain(in_its_place)
            .collect();
        let files = self.back_up_files(&self.without_other_spellings(on_disk))?;
        // The names go to Git and back as text.
        if mixed
            || paths.iter().any(|path| path.to_str().is_none())
            || !self.flagged_paths()?.is_disjoint(&paths)
            || !self.can_resume(operation)?
        {
            return Ok(None);
        }

        let theirs = &(&paths - &own) - &known;
        let tree = self.tree_to_check_out(&commit, &committed, &index, &own, &theirs)?;
        let announced = self.announced_paths(&commit)?;
        let entries = self.index_info(
            &own | &(&submodules & &paths),
            &index,
            commit.as_str().len(),
            &announced,
        )?;
        Ok(Some(SavedOperation {
            head,
            tree,
            files,
            entries,
            announced: listed(announced.iter().filter(|path| paths.contains(*path))),
            state: self.operation_state()?,
            refs: self.operation_refs(operation)?,
            left: Vec::new(),
        }))
    }

    /// The commit the abort goes back to, when that isn't the one checked
    /// out.
    fn abort_target(&self, operation: InProgress) -> Result<Option<Oid>> {
        let names: &[&str] = match operation {
            InProgress::Rebase => &["rebase-merge/orig-head", "rebase-apply/orig-head"],
            InProgress::CherryPick | InProgress::Revert => &["sequencer/head"],
            InProgress::ApplyMailbox => &["ORIG_HEAD"],
            InProgress::Merge | InProgress::Bisect => &[],
        };
        for name in names {
            let path = self.git_dir().join(name);
            match std::fs::read_to_string(&path) {
                Ok(target) => return Ok(Some(Oid::new(target.trim()))),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(source) => return Err(Error::Io { path, source }),
            }
        }
        Ok(None)
    }

    /// Refuses when Git would delete a folder to put a file in its place,
    /// and there is something in it that can't be saved: another repository,
    /// or what is in a submodule's folder. `target` lists what the abort goes
    /// back to, and it only writes those of `written`, when given.
    fn refuse_lost_folders(
        &self,
        target: &[u8],
        submodules: &BTreeSet<PathBuf>,
        written: Option<&BTreeSet<PathBuf>>,
    ) -> Result<()> {
        for (path, entry) in entries_of(target) {
            let full = self.root().join(&path);
            if entry.starts_with(SUBMODULE.as_bytes())
                || written.is_some_and(|written| !written.contains(&path))
                || self.blocked_by(&path).is_some()
                || !full.symlink_metadata().is_ok_and(|m| m.is_dir())
            {
                continue;
            }
            // A submodule's own repository is in this one's Git folder. One
            // further in may have its own right there.
            let spare = full.join(".git").is_file()
                && !holds_repository_below(&full)
                && !self.has_changes_inside(&path)?;
            let in_use = std::fs::read_dir(&full).is_ok_and(|mut entries| entries.next().is_some());
            if !spare && (holds_repository(&full) || (submodules.contains(&path) && in_use)) {
                return Err(Error::Refused(format!(
                    "{0} is a folder now, and aborting would delete it with everything in it to put a file there. Move {0} out of the way, then abort again.",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    /// Files marked assume-unchanged that were edited. Git says nothing of
    /// the edit, and a hard reset takes it back all the same.
    fn edited_behind_a_flag(&self) -> Result<BTreeSet<PathBuf>> {
        let listed = self.run_git(["ls-files", "-v", "-z"])?.stdout;
        let flagged: Vec<PathBuf> = split(&listed)
            .filter(|entry| entry[0].is_ascii_lowercase())
            .filter_map(|entry| Some(path_from_bytes(entry.get(2..)?)))
            .filter(|path| self.blocked_by(path).is_none())
            .filter(|path| !self.is_checked_out_submodule(path))
            .collect();
        if flagged.is_empty() {
            return Ok(BTreeSet::new());
        }
        let index = self.run_git(["ls-files", "-s", "-z"])?.stdout;
        let index: HashMap<PathBuf, String> = entries_of(&index)
            .filter_map(|(path, entry)| Some((path, entry_fields(entry)?.1)))
            .collect();
        let mut edited = BTreeSet::new();
        for file in self.back_up_files(&flagged)? {
            if !self.is_as_checked_out(&file, index.get(&file.path), "")? {
                edited.insert(file.path);
            }
        }
        Ok(edited)
    }

    /// Whether `file` holds what Git writes for `object`, the file of that
    /// name in `tree`, or in the index when that is empty.
    fn is_as_checked_out(
        &self,
        file: &FileBackup,
        object: Option<&String>,
        tree: &str,
    ) -> Result<bool> {
        let (Some(blob), Some(object)) = (&file.blob, object) else {
            return Ok(false);
        };
        if blob.as_str() == object || file.link {
            return Ok(blob.as_str() == object);
        }
        let mut name = OsString::from(format!("{tree}:"));
        name.push(&file.path);
        let args = [OsString::from("cat-file"), "--filters".into(), name];
        let written = self
            .git()
            .run_unchecked(&self.git().command(args).cwd(self.root()))?;
        let full = self.root().join(&file.path);
        Ok(written.status.success() && std::fs::read(&full).map_err(at(&full))? == written.stdout)
    }

    /// Whether `submodule` has edits or files of its own, or may have: a file
    /// marked assume-unchanged or skip-worktree hides them.
    fn has_changes_inside(&self, submodule: &Path) -> Result<bool> {
        let run = |args: &[&str]| {
            let command = self.git().command(args.iter().copied());
            self.git()
                .run_unchecked(&command.cwd(self.root().join(submodule)))
        };
        let status = run(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
            "--ignore-submodules=none",
        ])?;
        let flags = run(&["ls-files", "-v", "-z"])?;
        Ok(!status.status.success()
            || !status.stdout.is_empty()
            || !flags.status.success()
            || split(&flags.stdout).any(|e| e[0].is_ascii_lowercase() || e[0] == b'S'))
    }

    /// Files only announced with `git add --intent-to-add`: Git says
    /// something else of one when it is told to leave those out.
    fn announced_paths(&self, commit: &Oid) -> Result<BTreeSet<PathBuf>> {
        let list = |announced: &str| -> Result<BTreeSet<(Vec<u8>, PathBuf)>> {
            let output = self.run_git([
                "diff",
                "--cached",
                "--name-status",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-relative",
                announced,
                commit.as_str(),
                "--",
            ])?;
            let mut fields = split(&output.stdout);
            let mut found = BTreeSet::new();
            while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
                found.insert((status.to_vec(), path_from_bytes(path)));
            }
            Ok(found)
        };
        let visible = list("--ita-visible-in-index")?;
        let invisible = list("--ita-invisible-in-index")?;
        Ok(visible
            .symmetric_difference(&invisible)
            .map(|(_, path)| path.clone())
            .collect())
    }

    /// The step that brings `saved` back, after the abort left `after`.
    /// `None` when something is still in progress.
    #[must_use]
    pub fn undo_abort(&self, mut saved: SavedOperation, after: &RefState) -> Option<UndoStep> {
        // A cherry-pick's abort goes back on the same branch; a rebase's goes
        // from a detached commit to the branch.
        let same = match &saved.head {
            HeadRef::Branch(name, _) => after.head.branch() == Some(name),
            HeadRef::Detached(_) => true,
        };
        if !same || after.busy || self.has_sequence() {
            return None;
        }
        let plan = self.resume_plan(&saved, after.head.oid()?).ok()?;
        saved.left = plan
            .old
            .into_iter()
            .map(|path| {
                let stamp = stamp(&self.root().join(&path));
                (path, stamp)
            })
            .collect();
        Some(UndoStep::ResumeOperation {
            saved: Box::new(saved),
            expect: after.head.clone(),
        })
    }

    fn has_sequence(&self) -> bool {
        STATE_FOLDERS
            .iter()
            .any(|folder| self.git_dir().join(folder).exists())
    }

    /// Whether `operation` can go on after it was aborted and put back.
    fn can_resume(&self, operation: InProgress) -> Result<bool> {
        let dir = self.git_dir();
        if operation == InProgress::ApplyMailbox {
            return Ok(false);
        }
        // Aborting brings set aside changes back and drops the stash that
        // holds them.
        let set_aside =
            self.run_git_unchecked(["rev-parse", "-q", "--verify", "MERGE_AUTOSTASH"])?;
        if set_aside.status.success() || dir.join("rebase-merge/autostash").exists() {
            return Ok(false);
        }
        if operation == InProgress::Rebase {
            // Commands can name files that are gone by then, and labels are
            // references the abort deletes.
            let plain = std::fs::read_to_string(dir.join("rebase-merge/git-rebase-todo"))
                .is_ok_and(|todo| {
                    todo.lines().all(|line| {
                        !matches!(
                            line.split_whitespace().next(),
                            Some("exec" | "x" | "label" | "l" | "reset" | "t" | "merge" | "m")
                        )
                    })
                });
            let labels = self.run_git(["for-each-ref", "--count=1", "refs/rewritten/"])?;
            if !plain || !labels.stdout.is_empty() {
                return Ok(false);
            }
        }
        let sparse = self.run_git_unchecked(["config", "--bool", "core.sparseCheckout"])?;
        Ok(sparse.stdout_lossy().trim() != "true")
    }

    /// Paths `git diff` with `args` lists, whatever the settings for
    /// submodules say.
    fn differing_paths(&self, args: &[&str]) -> Result<BTreeSet<PathBuf>> {
        let mut full = vec![
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-relative",
            "--ignore-submodules=none",
        ];
        full.extend_from_slice(args);
        full.push("--");
        let output = self.run_git(full)?;
        Ok(split(&output.stdout).map(path_from_bytes).collect())
    }

    /// Files marked assume-unchanged or skip-worktree, whose edits Git
    /// doesn't see.
    fn flagged_paths(&self) -> Result<BTreeSet<PathBuf>> {
        let output = self.run_git(["ls-files", "-v", "-z"])?;
        Ok(split(&output.stdout)
            .filter(|entry| entry[0].is_ascii_lowercase() || entry[0] == b'S')
            .filter_map(|entry| Some(path_from_bytes(entry.get(2..)?)))
            .collect())
    }

    /// `paths` without those that only find a file because the disk takes
    /// another of them for the same name, as a Mac's does with `a` and `A`.
    fn without_other_spellings(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut spellings: HashMap<String, usize> = HashMap::new();
        for path in &paths {
            *spellings.entry(any_case(path)).or_default() += 1;
        }
        let mut folders: HashMap<PathBuf, HashSet<OsString>> = HashMap::new();
        let mut exact = |path: &Path| {
            path.ancestors().all(|path| {
                let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                    return true;
                };
                folders
                    .entry(folder.to_path_buf())
                    .or_insert_with(|| {
                        std::fs::read_dir(self.root().join(folder))
                            .into_iter()
                            .flatten()
                            .flatten()
                            .map(|entry| entry.file_name())
                            .collect()
                    })
                    .contains(name)
            })
        };
        let on_disk: HashSet<String> = paths
            .iter()
            .filter(|path| spellings[&any_case(path)] > 1 && exact(path))
            .map(|path| any_case(path))
            .collect();
        paths
            .into_iter()
            .filter(|path| !on_disk.contains(&any_case(path)) || exact(path))
            .collect()
    }

    /// Files among `paths` that Git LFS keeps and that are as the last commit
    /// or the other side has them: it can check them out again, and its name
    /// for one changes with any byte. They are large, so they aren't copied. Any other file
    /// is, as line endings or a filter can hide an edit from Git. When the
    /// attributes are among `paths`, so are these: Git checks them out when
    /// the attributes aren't back yet, and would write pointers.
    fn unchanged_lfs_files(
        &self,
        paths: &BTreeSet<PathBuf>,
        index: &[u8],
    ) -> Result<BTreeSet<PathBuf>> {
        if paths.iter().any(|path| path.ends_with(".gitattributes")) {
            return Ok(BTreeSet::new());
        }
        let attributes = self.git().run(
            &self
                .git()
                .command(["check-attr", "-z", "--stdin", "filter"])
                .cwd(self.root())
                .stdin(listed(paths.iter())),
        )?;
        // The path, `filter` and its value, over and over.
        let fields: Vec<&[u8]> = attributes.stdout.split(|byte| *byte == 0).collect();
        let lfs: BTreeSet<PathBuf> = fields
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|field| field[2] == b"lfs")
            .map(|field| path_from_bytes(field[0]))
            .collect();
        if lfs.is_empty() {
            return Ok(lfs);
        }
        let edited = self.differing_paths(&["--ignore-submodules=all"])?;
        let mut own = self.differing_paths(&["--cached", "HEAD"])?;
        if let Some(other) = self.other_side()? {
            own = &own & &self.differing_paths(&["--cached", other.as_str()])?;
        }
        Ok(entries_of(index)
            .filter(|(path, entry)| {
                is_settled(entry)
                    && lfs.contains(path)
                    && !edited.contains(path)
                    && !own.contains(path)
            })
            .map(|(path, _)| path)
            .collect())
    }

    /// The commit whose files the operation brings in.
    fn other_side(&self) -> Result<Option<Oid>> {
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD^",
            "REBASE_HEAD",
        ] {
            let name = format!("{name}^{{commit}}");
            let output = self.run_git_unchecked(["rev-parse", "-q", "--verify", name.as_str()])?;
            if output.status.success() {
                return Ok(Some(Oid::new(output.stdout_lossy().trim())));
            }
        }
        Ok(None)
    }

    /// The tree of `commit`, whose files `committed` lists, without `own`
    /// and with `theirs` as they are in `index`.
    fn tree_to_check_out(
        &self,
        commit: &Oid,
        committed: &[u8],
        index: &[u8],
        own: &BTreeSet<PathBuf>,
        theirs: &BTreeSet<PathBuf>,
    ) -> Result<Oid> {
        let scratch = Scratch(self.git_dir().join(scratch_name("bonsai-abort-index")));
        let mut info = Vec::new();
        for (path, _) in entries_of(committed) {
            if own.contains(&path) || theirs.contains(&path) {
                remove_entry(&mut info, &path, commit.as_str().len());
            }
        }
        for (path, entry) in entries_of(index) {
            if theirs.contains(&path) && is_settled(entry) {
                info.extend_from_slice(entry);
            }
        }
        self.with_index(&scratch.0, &["read-tree", commit.as_str()], Vec::new())?;
        self.with_index(
            &scratch.0,
            &["update-index", "--replace", "-z", "--index-info"],
            info,
        )?;
        let tree = self.with_index(&scratch.0, &["write-tree"], Vec::new())?;
        Ok(Oid::new(tree.trim()))
    }

    /// Runs Git with another index file, whole in itself.
    fn with_index(&self, index: &Path, args: &[&str], stdin: Vec<u8>) -> Result<String> {
        let mut full = vec!["-c", "core.splitIndex=false"];
        full.extend_from_slice(args);
        let output = self.git().run(
            &self
                .git()
                .command(full)
                .cwd(self.root())
                .env("GIT_INDEX_FILE", index.as_os_str())
                .stdin(stdin),
        )?;
        Ok(output.stdout_lossy())
    }

    /// What `git update-index --index-info` needs to bring back the entries
    /// of `paths`, and those of conflicts marked resolved, which Git can then
    /// still open again.
    fn index_info(
        &self,
        mut paths: BTreeSet<PathBuf>,
        index: &[u8],
        width: usize,
        announced: &BTreeSet<PathBuf>,
    ) -> Result<Vec<u8>> {
        let resolved = self.run_git(["ls-files", "--resolve-undo", "-z"])?.stdout;
        let resolved_paths: BTreeSet<PathBuf> =
            entries_of(&resolved).map(|(path, _)| path).collect();
        paths.extend(resolved_paths.iter().cloned());

        let mut info = Vec::new();
        for path in &paths {
            remove_entry(&mut info, path, width);
        }
        // Git notes what a conflict was when its entries are taken out.
        info.extend_from_slice(&resolved);
        for path in &resolved_paths {
            remove_entry(&mut info, path, width);
        }
        for (path, entry) in entries_of(index) {
            if paths.contains(&path) && !announced.contains(&path) {
                info.extend_from_slice(entry);
            }
        }
        Ok(info)
    }

    fn operation_state(&self) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let dir = self.git_dir();
        let mut names = Vec::new();
        for folder in STATE_FOLDERS {
            let mut folders = vec![PathBuf::from(folder)];
            while let Some(folder) = folders.pop() {
                let entries = std::fs::read_dir(dir.join(&folder));
                for entry in entries.into_iter().flatten().flatten() {
                    let name = folder.join(entry.file_name());
                    if dir.join(&name).is_dir() {
                        folders.push(name);
                    } else {
                        names.push(name);
                    }
                }
            }
        }
        names.extend(
            STATE_FILES
                .iter()
                .map(PathBuf::from)
                .filter(|name| dir.join(name).exists()),
        );
        names
            .into_iter()
            .map(|name| {
                let path = dir.join(&name);
                let bytes = std::fs::read(&path).map_err(|source| Error::Io { path, source })?;
                Ok((name, bytes))
            })
            .collect()
    }

    fn operation_refs(&self, operation: InProgress) -> Result<Vec<(String, Oid)>> {
        let mut refs = Vec::new();
        for name in STATE_REFS {
            // `REBASE_HEAD` stays behind when a rebase is done.
            if name == "REBASE_HEAD" && operation != InProgress::Rebase {
                continue;
            }
            let output = self.run_git_unchecked(["rev-parse", "-q", "--verify", name])?;
            let oid = output.stdout_lossy().trim().to_owned();
            if !oid.is_empty() {
                refs.push((name.to_owned(), Oid::new(&oid)));
            }
        }
        Ok(refs)
    }

    /// Refuses unless the repository is as the abort left it, before
    /// anything is written.
    pub(crate) fn check_resume(
        &self,
        saved: &SavedOperation,
        expect: &HeadRef,
        state: &RefState,
    ) -> Result<()> {
        let refuse = |message: String| Err(Error::Refused(message));
        let Some(now) = expect.oid().filter(|_| state.head == *expect) else {
            return refuse(
                "Another commit was checked out since the abort, so it can't be undone.".into(),
            );
        };
        if self.has_sequence() {
            return refuse("Finish the operation in progress before undoing.".into());
        }
        // Git starts a merge only with nothing staged: it would go into the
        // merge's commit.
        let staged = self.differing_paths(&["--cached", now.as_str()])?;
        if let Some(path) = staged.first() {
            return refuse(format!(
                "{} was staged since the abort, and would become part of what comes back. Commit, stash or unstage it, then undo again.",
                path.display()
            ));
        }
        let plan = self.resume_plan(saved, now)?;
        let mut edited = self.differing_paths(&["--ignore-submodules=all", now.as_str()])?;
        edited.extend(self.flagged_paths()?);
        let hidden = self.hidden_edit_since(saved, now)?;
        if let Some(path) = plan
            .old
            .iter()
            .find(|p| edited.contains(*p))
            .or(hidden.as_ref())
        {
            return refuse(format!(
                "{0} was changed since the abort, and undoing would replace it. Commit or stash your changes, then undo again.",
                path.display()
            ));
        }
        // The rebase moves these when it ends.
        for (name, bytes) in &saved.state {
            if name == Path::new("rebase-merge/update-refs") {
                for name in String::from_utf8_lossy(bytes).lines() {
                    if let Some(branch) = name.strip_prefix("refs/heads/")
                        && Some(branch) != state.head.branch()
                        && let Some(place) = self.branch_in_use(name)?
                    {
                        return refuse(format!(
                            "Bonsai can't undo this because the rebase would move {branch}, which is {place}."
                        ));
                    }
                }
            }
        }
        self.check_saved_objects(saved)
    }

    /// A file written since the abort that isn't what Git would check out of
    /// `now`, whether or not Git sees a change: line endings or a filter can
    /// hide one.
    fn hidden_edit_since(&self, saved: &SavedOperation, now: &Oid) -> Result<Option<PathBuf>> {
        let written: Vec<PathBuf> = saved
            .left
            .iter()
            .filter(|(path, left)| stamp(&self.root().join(path)) != *left)
            .map(|(path, _)| path.clone())
            .collect();
        if written.is_empty() {
            return Ok(None);
        }
        let committed = self.run_git(["ls-tree", "-r", "-z", now.as_str()])?.stdout;
        let committed: HashMap<PathBuf, String> = entries_of(&committed)
            .filter_map(|(path, entry)| {
                // `<mode> blob <object>`
                Some((path, entry_fields(entry)?.2))
            })
            .collect();
        for file in self.back_up_files(&written)? {
            if !self.is_as_checked_out(&file, committed.get(&file.path), now.as_str())? {
                return Ok(Some(file.path));
            }
        }
        Ok(None)
    }

    /// Refuses when Git has cleaned up something `saved` needs.
    fn check_saved_objects(&self, saved: &SavedOperation) -> Result<()> {
        let mut names: BTreeSet<String> = BTreeSet::from([saved.tree.to_string()]);
        names.extend(saved.head.oid().map(ToString::to_string));
        names.extend(saved.refs.iter().map(|(_, oid)| oid.to_string()));
        names.extend(
            saved
                .files
                .iter()
                .filter_map(|file| Some(file.blob.as_ref()?.to_string())),
        );
        for (name, bytes) in &saved.state {
            if name.as_os_str() == "MERGE_HEAD" {
                names.extend(String::from_utf8_lossy(bytes).lines().map(str::to_owned));
            }
        }
        for (_, entry) in entries_of(&saved.entries) {
            // Not the commit of a submodule, nor a line that removes one.
            if let Some((mode, oid, _)) = entry_fields(entry)
                && mode != SUBMODULE
            {
                names.insert(oid);
            }
        }
        let names: String = names.into_iter().map(|name| name + "\n").collect();
        let found = self.git().run(
            &self
                .git()
                .command(["cat-file", "--batch-check"])
                .cwd(self.root())
                .stdin(names),
        )?;
        if found
            .stdout_lossy()
            .lines()
            .any(|line| line.ends_with(" missing"))
        {
            return Err(Error::Refused(
                "Git has cleaned up what was in progress, so the abort can't be undone.".into(),
            ));
        }
        Ok(())
    }

    /// Which files bringing `saved` back replaces and makes.
    fn resume_plan(&self, saved: &SavedOperation, now: &Oid) -> Result<Plan> {
        let differ = self.run_git([
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-renames",
            now.as_str(),
            saved.tree.as_str(),
        ])?;
        let mut plan = Plan::default();
        let mut fields = split(&differ.stdout);
        // `:<mode> <mode> <object> <object> <status>`, then the path.
        while let (Some(modes), Some(path)) = (fields.next(), fields.next()) {
            let modes = String::from_utf8_lossy(modes).into_owned();
            let mut modes = modes.trim_start_matches(':').split(' ');
            let is_file = |mode: Option<&str>| {
                mode.is_some_and(|mode| mode != SUBMODULE && !mode.starts_with("000000"))
            };
            let path = path_from_bytes(path);
            if is_file(modes.next()) {
                plan.old.insert(path.clone());
            }
            if is_file(modes.next()) {
                plan.new.insert(path);
            }
        }
        plan.new.extend(
            saved
                .files
                .iter()
                .filter(|file| file.blob.is_some())
                .map(|file| file.path.clone()),
        );
        Ok(plan)
    }

    /// Puts the operation back in progress, after [`Self::check_resume`].
    /// When a step fails, or something is in the way, all of it is taken
    /// back.
    pub(crate) fn resume_operation(&self, saved: &SavedOperation, expect: &HeadRef) -> Result<()> {
        let (Some(now), Some(target)) = (expect.oid(), saved.head.oid()) else {
            return Err(Error::Refused("There's no commit to go back to.".into()));
        };
        let mut plan = self.resume_plan(saved, now)?;
        // No other Git changes the index until this is dropped.
        let _lock = self.lock_index()?;
        // What needs room on the disk comes first.
        let staging = Scratch(self.git_dir().join(scratch_name("bonsai-resume")));
        for (name, bytes) in &saved.state {
            let path = staging.0.join("state").join(name);
            make_parent(&path)?;
            std::fs::write(&path, bytes).map_err(at(&path))?;
        }
        let index = staging.0.join("index");
        make_parent(&index)?;
        std::fs::copy(self.git_dir().join("index"), &index).map_err(at(&index))?;

        // What the abort left as it was stays, and isn't this undo's to
        // delete if it fails. A file about to be set aside under another
        // spelling of its name isn't one of them.
        let old: HashSet<String> = plan.old.iter().map(|path| any_case(path)).collect();
        let there: Vec<PathBuf> = plan
            .new
            .iter()
            .filter(|path| !old.contains(&any_case(path)))
            .filter(|path| {
                let full = self.root().join(path);
                self.blocked_by(path).is_none()
                    && full.symlink_metadata().is_ok_and(|m| !m.is_dir())
            })
            .cloned()
            .collect();
        for now in self.back_up_files(&there)? {
            if saved.files.iter().any(|file| file.same_contents(&now)) {
                plan.new.remove(&now.path);
            }
        }

        let mut done = Done::default();
        let resumed = self.resume_in(saved, expect, (now, target), &plan, &staging.0, &mut done);
        if let Err(error) = resumed {
            return Err(match self.take_back(saved, expect, now, &plan, &done) {
                Ok(()) => error,
                // Whatever couldn't go back stays where it was set aside.
                Err(also) => {
                    let kept = staging.keep();
                    Error::Refused(format!(
                        "{error}\n\nPutting the files back failed too: {also}\n\nThey are in {}.",
                        kept.display()
                    ))
                }
            });
        }
        Ok(())
    }

    fn resume_in(
        &self,
        saved: &SavedOperation,
        expect: &HeadRef,
        (now, target): (&Oid, &Oid),
        plan: &Plan,
        staging: &Path,
        done: &mut Done,
    ) -> Result<()> {
        for path in &plan.old {
            let (from, to) = (self.root().join(path), staging.join("files").join(path));
            if from.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                move_file(&from, &to)?;
                done.set_aside.push((from.clone(), to));
                self.remove_empty_parents(&from);
            }
        }
        // What is there now isn't Git's: an ignored or untracked file.
        for path in &plan.new {
            let full = self.root().join(path);
            match full.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() => {
                    // Git removes an empty folder, as this does.
                    if std::fs::remove_dir(&full).is_err() {
                        return Err(Error::Refused(format!(
                            "{0} is a folder now, so the file can't be put back. Move the folder {0} away, then undo again.",
                            path.display()
                        )));
                    }
                }
                Ok(_) => {
                    return Err(Error::Refused(format!(
                        "{0} was made since the abort, and undoing would replace it. Move {0} away, then undo again.",
                        path.display()
                    )));
                }
                Err(_) => self.refuse_inside_other(path, "undo again")?,
            }
        }

        done.writing = true;
        let index = staging.join("index");
        let git = |args: &[&str], stdin: Vec<u8>| self.with_index(&index, args, stdin).map(|_| ());
        git(
            &[
                "-c",
                "submodule.recurse=false",
                "read-tree",
                "-m",
                "-u",
                now.as_str(),
                saved.tree.as_str(),
            ],
            Vec::new(),
        )?;
        self.restore_files(&saved.files, plan)?;
        git(
            &["update-index", "--replace", "-z", "--index-info"],
            saved.entries.clone(),
        )?;
        let announced: Vec<PathBuf> = split(&saved.announced)
            .map(path_from_bytes)
            .filter(|path| self.root().join(path).symlink_metadata().is_ok())
            .collect();
        if !announced.is_empty() {
            git(
                &[
                    "--literal-pathspecs",
                    "add",
                    "--force",
                    "--intent-to-add",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                listed(announced.iter()),
            )?;
        }
        // Git reads the files again, or they would look changed. It fails
        // over conflicts, which are meant to be there.
        let _ = git(&["update-index", "-q", "--refresh"], Vec::new());

        done.state = true;
        let reason = "bonsai: undo abort";
        let (now, target) = (now.as_str(), target.as_str());
        if matches!(saved.head, HeadRef::Detached(_)) {
            self.run_git(["update-ref", "-m", reason, "--no-deref", "HEAD", target])?;
        } else if saved.head != *expect {
            self.run_git(["update-ref", "-m", reason, "HEAD", target, now])?;
        }
        for (name, oid) in &saved.refs {
            self.run_git(["update-ref", "--no-deref", name.as_str(), oid.as_str()])?;
        }
        // Whole folders at once, so that Git never sees half of one.
        for name in STATE_FOLDERS.iter().chain(&STATE_FILES) {
            let from = staging.join("state").join(name);
            if from.exists() {
                let to = self.git_dir().join(name);
                std::fs::rename(&from, &to).map_err(at(&to))?;
            }
        }
        let real = self.git_dir().join("index");
        std::fs::rename(&index, &real).map_err(at(&real))
    }

    /// Writes files back, reading many at a time, but not too much at once:
    /// starting Git for each would take long after a large merge.
    fn restore_files(&self, files: &[FileBackup], plan: &Plan) -> Result<()> {
        const AT_ONCE: usize = 64 << 20;
        let files: Vec<(&FileBackup, &str)> = files
            .iter()
            .filter(|file| plan.new.contains(&file.path))
            .filter_map(|file| Some((file, file.blob.as_ref()?.as_str())))
            .collect();
        let read = |kind: &str, files: &[(&FileBackup, &str)]| {
            let names: Vec<&str> = files.iter().map(|(_, blob)| *blob).collect();
            self.git().run(
                &self
                    .git()
                    .command(["cat-file", kind])
                    .cwd(self.root())
                    .stdin(names.join("\n") + "\n"),
            )
        };
        // `<object> blob <size>`
        let size = |line: &[u8]| -> Option<usize> {
            String::from_utf8_lossy(line)
                .split(' ')
                .nth(2)?
                .parse()
                .ok()
        };
        let gone =
            || Error::Refused("Bonsai can't undo this because its copy of a file is gone.".into());
        if files.is_empty() {
            return Ok(());
        }
        let sizes: Vec<usize> = split_lines(&read("--batch-check", &files)?.stdout)
            .map(|line| size(line).ok_or_else(gone))
            .collect::<Result<_>>()?;
        let mut start = 0;
        while start < files.len() {
            let mut end = start + 1;
            let mut total = sizes[start];
            while end < files.len() && end - start < 1000 && total + sizes[end] <= AT_ONCE {
                total += sizes[end];
                end += 1;
            }
            let output = read("--batch", &files[start..end])?;
            // That line, then as many bytes and a line end.
            let mut rest = output.stdout.as_slice();
            for (file, _) in &files[start..end] {
                let line = rest.iter().position(|b| *b == b'\n').ok_or_else(gone)?;
                let last = line + 1 + size(&rest[..line]).ok_or_else(gone)?;
                let bytes = rest.get(line + 1..last).ok_or_else(gone)?;
                self.write_restored(file, bytes)?;
                rest = rest.get(last + 1..).unwrap_or_default();
            }
            start = end;
        }
        Ok(())
    }

    /// Goes back to how the abort left things. The index was never touched.
    fn take_back(
        &self,
        saved: &SavedOperation,
        expect: &HeadRef,
        now: &Oid,
        plan: &Plan,
        done: &Done,
    ) -> Result<()> {
        // One that can't go back doesn't keep the rest from it.
        let mut failed = Ok(());
        if done.writing {
            // All of these were checked not to be there before.
            for path in &plan.new {
                let full = self.root().join(path);
                if self.blocked_by(path).is_none()
                    && full.symlink_metadata().is_ok_and(|m| !m.is_dir())
                {
                    failed = failed.and(std::fs::remove_file(&full).map_err(at(&full)));
                    self.remove_empty_parents(&full);
                }
            }
        }
        for (from, aside) in done.set_aside.iter().rev() {
            failed = failed.and(move_file(aside, from));
        }
        if done.state {
            for name in STATE_FILES.iter().rev().chain(&STATE_FOLDERS) {
                let path = self.git_dir().join(name);
                if saved.state.iter().any(|(saved, _)| saved.starts_with(name)) {
                    drop(Scratch(path));
                }
            }
            for (name, _) in &saved.refs {
                let _ = self.run_git(["update-ref", "--no-deref", "-d", name.as_str()]);
            }
            let reason = "bonsai: undo abort failed";
            if let (HeadRef::Detached(_), HeadRef::Branch(name, _)) = (&saved.head, expect) {
                let name = format!("refs/heads/{name}");
                // Still on the branch when this is what failed.
                if self.run_git(["symbolic-ref", "-q", "HEAD"]).is_err() {
                    self.run_git(["symbolic-ref", "-m", reason, "HEAD", name.as_str()])?;
                }
            } else if self.ref_state()?.head != *expect {
                self.run_git(["update-ref", "-m", reason, "HEAD", now.as_str()])?;
            }
        }
        failed
    }

    /// Removes the folders above `file` that are empty now, as Git does.
    fn remove_empty_parents(&self, file: &Path) {
        for folder in file.ancestors().skip(1) {
            if folder == self.root() || std::fs::remove_dir(folder).is_err() {
                break;
            }
        }
    }

    /// Takes Git's lock on the index.
    fn lock_index(&self) -> Result<Scratch> {
        let path = self.git_dir().join("index.lock");
        match std::fs::File::create_new(&path) {
            Ok(_) => Ok(Scratch(path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(Error::Refused(
                "Another Git command is at work in this repository. Undo again once it's done."
                    .into(),
            )),
            Err(source) => Err(Error::Io { path, source }),
        }
    }
}

/// What bringing an operation back does to the work tree.
#[derive(Default)]
struct Plan {
    /// Files of the commit checked out now that are replaced or go.
    old: BTreeSet<PathBuf>,
    /// Files that are written.
    new: BTreeSet<PathBuf>,
}

/// How far bringing an operation back got.
#[derive(Default)]
struct Done {
    /// Where files were and where they are now.
    set_aside: Vec<(PathBuf, PathBuf)>,
    /// New files may have been written.
    writing: bool,
    /// HEAD and the state in the Git folder may have been.
    state: bool,
}

/// A temporary file or folder, deleted when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn keep(self) -> PathBuf {
        std::mem::ManuallyDrop::new(self).0.clone()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::fs::remove_file(&self.0).is_err() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> Error + use<> {
    let path = path.to_path_buf();
    move |source| Error::Io { path, source }
}

fn make_parent(path: &Path) -> Result<()> {
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .map_err(at(path))
}

/// Moves a file or link, to another disk too: a Git folder needn't be on
/// the one its work tree is on.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    make_parent(to)?;
    match std::fs::rename(from, to) {
        Err(error) if error.kind() == ErrorKind::CrossesDevices => {}
        moved => return moved.map_err(at(from)),
    }
    #[cfg(unix)]
    if from.is_symlink() {
        let target = std::fs::read_link(from).map_err(at(from))?;
        std::os::unix::fs::symlink(target, to).map_err(at(to))?;
        return std::fs::remove_file(from).map_err(at(from));
    }
    std::fs::copy(from, to).map_err(at(from))?;
    std::fs::remove_file(from).map_err(at(from))
}

/// Whether there is a Git repository in `folder` or below it.
fn holds_repository(folder: &Path) -> bool {
    folder.join(".git").symlink_metadata().is_ok() || holds_repository_below(folder)
}

fn holds_repository_below(folder: &Path) -> bool {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry.file_name() != ".git"
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                && holds_repository(&entry.path())
        })
}

/// The same for two paths a disk that ignores case takes for one.
fn any_case(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn split_lines(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
}

fn split(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
}

fn listed<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Vec<u8> {
    paths
        .flat_map(|path| [path.as_os_str().as_encoded_bytes(), b"\0"].concat())
        .collect()
}

/// Adds the line that takes `path` out of the index.
fn remove_entry(info: &mut Vec<u8>, path: &Path, width: usize) {
    info.extend_from_slice(format!("0 {}\t", "0".repeat(width)).as_bytes());
    info.extend_from_slice(path.as_os_str().as_encoded_bytes());
    info.push(0);
}

/// Each `<mode> <object> <stage>\t<path>` of `list`, which ends in a NUL,
/// with its path.
fn entries_of(list: &[u8]) -> impl Iterator<Item = (PathBuf, &[u8])> {
    list.split_inclusive(|byte| *byte == 0).filter_map(|entry| {
        let tab = entry.iter().position(|byte| *byte == b'\t')?;
        Some((path_from_bytes(&entry[tab + 1..entry.len() - 1]), entry))
    })
}

/// Whether an entry of the index is no side of a conflict.
fn is_settled(entry: &[u8]) -> bool {
    entry_fields(entry).is_some_and(|(_, _, stage)| stage == "0")
}

/// An entry's mode, object and stage; `None` for a line that removes one.
fn entry_fields(entry: &[u8]) -> Option<(String, String, String)> {
    let tab = entry.iter().position(|byte| *byte == b'\t')?;
    let text = String::from_utf8_lossy(&entry[..tab]).into_owned();
    let mut fields = text.split(' ').map(str::to_owned);
    Some((fields.next()?, fields.next()?, fields.next()?))
}
