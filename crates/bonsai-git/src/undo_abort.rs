//! Undoing Abort: the merge, cherry-pick, revert or rebase it ended comes
//! back as it was, conflicts and resolutions included.

use std::{
    collections::HashSet,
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
/// Commits Git keeps as references, which needn't be files.
const STATE_REFS: [&str; 3] = ["REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"];

/// An operation in progress, saved before it was aborted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedOperation {
    /// What was checked out while it was in progress.
    head: HeadRef,
    /// A tree of that commit with `files` as Git would commit them, for Git
    /// to check out.
    tree: Oid,
    /// The files the abort puts back, as they were on disk, byte for byte.
    files: Vec<FileBackup>,
    /// Paths whose entries in the index the abort changes.
    paths: Vec<PathBuf>,
    /// Input for `git update-index --index-info` that brings those back,
    /// each side of a conflict included.
    entries: Vec<u8>,
    /// Paths in the Git folder and what they held.
    state: Vec<(PathBuf, Vec<u8>)>,
    refs: Vec<(String, Oid)>,
}

impl Repository {
    /// Saves the operation in progress, to bring back when its abort is
    /// undone with [`UndoStep::ResumeOperation`]. `None` when it couldn't
    /// come back whole: a bisect or patches being applied, set aside
    /// changes, a rebase that runs commands or remakes merges, or a sparse
    /// checkout. The files an abort would throw away are saved all the
    /// same, for Recover Lost Files.
    ///
    /// # Errors
    /// When Git can't read or store the files.
    pub fn save_operation(&self) -> Result<Option<SavedOperation>> {
        let Some(operation) = self.in_progress() else {
            return Ok(None);
        };
        if operation == InProgress::Bisect {
            return Ok(None);
        }
        let head = self.ref_state()?.head;
        let Some(commit) = head.oid().cloned() else {
            return Ok(None);
        };
        let listed = self.run_git([
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            commit.as_str(),
            "--",
        ])?;
        let mut paths: Vec<PathBuf> = split(&listed.stdout).map(path_from_bytes).collect();
        // A rebase's abort is a hard reset: edits that aren't staged go too.
        if operation == InProgress::Rebase {
            let target = self.git_dir().join("rebase-merge/orig-head");
            if let Ok(target) = std::fs::read_to_string(target) {
                paths.extend(self.files_lost_by_hard_reset(target.trim())?);
            }
        }
        paths.sort();
        paths.dedup();
        // The names go to Git and back as text.
        if paths.iter().any(|path| path.to_str().is_none()) {
            return Ok(None);
        }
        // A folder there is a submodule, which the abort leaves alone, or
        // has files of its own in the list.
        let on_disk: Vec<PathBuf> = paths
            .iter()
            .filter(|path| !self.root().join(path).is_dir() || self.root().join(path).is_symlink())
            .cloned()
            .collect();
        let files = self.back_up_files(&on_disk)?;
        if !self.can_resume(operation)? {
            return Ok(None);
        }
        let tree = self.tree_of_files(&commit, &on_disk)?;
        let (paths, entries) = self.index_entries(paths, commit.as_str().len())?;
        Ok(Some(SavedOperation {
            head,
            tree,
            files,
            paths,
            entries,
            state: self.operation_state()?,
            refs: self.operation_refs(operation)?,
        }))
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

    /// What `git update-index --index-info` needs to bring the entries of
    /// `paths` back, and those of conflicts marked resolved, which Git can
    /// then still open again. With all the paths it covers. `width` is how long
    /// the repository's object names are.
    fn index_entries(
        &self,
        mut paths: Vec<PathBuf>,
        width: usize,
    ) -> Result<(Vec<PathBuf>, Vec<u8>)> {
        let resolved = self.run_git(["ls-files", "--resolve-undo", "-z"])?.stdout;
        let resolved_paths: HashSet<PathBuf> =
            entries_of(&resolved).map(|(path, _)| path).collect();
        paths.extend(resolved_paths.iter().cloned());
        paths.sort();
        paths.dedup();
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        let staged = self.run_git(["ls-files", "-s", "-z"])?.stdout;

        let mut info = Vec::new();
        let zero = "0".repeat(width);
        let remove = |info: &mut Vec<u8>, path: &Path| {
            info.extend_from_slice(format!("0 {zero}\t").as_bytes());
            info.extend_from_slice(path.as_os_str().as_encoded_bytes());
            info.push(0);
        };
        for path in &paths {
            remove(&mut info, path);
        }
        // Git notes what a conflict was when its entries are taken out.
        info.extend_from_slice(&resolved);
        for path in &resolved_paths {
            remove(&mut info, path);
        }
        for (path, entry) in entries_of(&staged) {
            if wanted.contains(&path) {
                info.extend_from_slice(entry);
            }
        }
        Ok((paths, info))
    }

    /// `commit`'s tree with `paths` as on disk.
    fn tree_of_files(&self, commit: &Oid, paths: &[PathBuf]) -> Result<Oid> {
        let index = self.git_dir().join(scratch_name("bonsai-abort-index"));
        let _scratch = Scratch(index.clone());
        let git = |args: &[&str], stdin: &[u8]| {
            let mut full = vec!["-c", "core.splitIndex=false"];
            full.extend_from_slice(args);
            self.git().run(
                &self
                    .git()
                    .command(full)
                    .cwd(self.root())
                    .env("GIT_INDEX_FILE", index.as_os_str())
                    .stdin(stdin),
            )
        };
        let mut list = Vec::new();
        for path in paths {
            list.extend_from_slice(path.as_os_str().as_encoded_bytes());
            list.push(0);
        }
        git(&["read-tree", commit.as_str()], b"")?;
        git(
            &[
                "update-index",
                "--add",
                "--remove",
                "--replace",
                "-z",
                "--stdin",
            ],
            &list,
        )?;
        let tree = git(&["write-tree"], b"")?;
        Ok(Oid::new(tree.stdout_lossy().trim()))
    }

    fn operation_state(&self) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let dir = self.git_dir();
        let mut names = Vec::new();
        for folder in STATE_FOLDERS {
            let mut folders = vec![PathBuf::from(folder)];
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(dir.join(&folder))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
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
        if STATE_FOLDERS
            .iter()
            .any(|folder| self.git_dir().join(folder).exists())
        {
            return refuse("Finish the operation in progress before undoing.".into());
        }
        // Staged or edited since. Git's own check covers only the files it
        // would write, and not their index entries.
        let changed = |args: &[&str]| -> Result<HashSet<PathBuf>> {
            let mut full = vec!["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"];
            full.extend_from_slice(args);
            full.extend_from_slice(&[now.as_str(), "--"]);
            let output = self.run_git(full)?;
            Ok(split(&output.stdout).map(path_from_bytes).collect())
        };
        let staged = changed(&["--cached"])?;
        let edited = changed(&["--ignore-submodules=all"])?;
        if let Some(path) = saved
            .paths
            .iter()
            .find(|path| staged.contains(*path))
            .or_else(|| {
                let mut files = saved.files.iter().map(|file| &file.path);
                files.find(|path| edited.contains(*path))
            })
        {
            return refuse(format!(
                "{0} was changed since the abort, and undoing would replace it. Commit or stash your changes, then undo again.",
                path.display()
            ));
        }
        // Git would write over an ignored file without a word.
        let new = self.run_git([
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--diff-filter=A",
            now.as_str(),
            saved.tree.as_str(),
        ])?;
        for path in split(&new.stdout).map(path_from_bytes) {
            self.refuse_inside_other(&path, "undo again")?;
            if self.root().join(&path).symlink_metadata().is_ok() {
                return refuse(format!(
                    "{0} was made since the abort, and undoing would replace it. Move {0} away, then undo again.",
                    path.display()
                ));
            }
        }
        self.check_saved_objects(saved)
    }

    /// Refuses when Git has cleaned up something `saved` needs.
    fn check_saved_objects(&self, saved: &SavedOperation) -> Result<()> {
        let mut names: Vec<String> = vec![saved.tree.to_string()];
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
            let entry = String::from_utf8_lossy(entry);
            let mut fields = entry.split([' ', '\t']);
            // Not the commit of a submodule, nor a line that removes one.
            if let (Some(mode), Some(oid)) = (fields.next(), fields.next())
                && mode.starts_with('1')
                && mode != "160000"
            {
                names.push(oid.to_owned());
            }
        }
        let found = self.git().run(
            &self
                .git()
                .command(["cat-file", "--batch-check"])
                .cwd(self.root())
                .stdin(names.join("\n") + "\n"),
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

    /// Puts the operation back in progress, after [`Self::check_resume`].
    /// Git writes the files, and refuses before the first when one holds
    /// other work. When a later step fails, all of it is taken back.
    pub(crate) fn resume_operation(&self, saved: &SavedOperation, expect: &HeadRef) -> Result<()> {
        let (Some(now), Some(target)) = (expect.oid(), saved.head.oid()) else {
            return Err(Error::Refused("There's no commit to go back to.".into()));
        };
        // What needs room on the disk comes first.
        let staging = self.git_dir().join(scratch_name("bonsai-resume"));
        let _scratch = Scratch(staging.clone());
        for (name, bytes) in &saved.state {
            let path = staging.join(name);
            let io = |source| Error::Io {
                path: path.clone(),
                source,
            };
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder).map_err(io)?;
            }
            std::fs::write(&path, bytes).map_err(io)?;
        }
        self.run_git_unchecked(["update-index", "-q", "--refresh"])?;
        self.run_git(["read-tree", "-m", "-u", now.as_str(), saved.tree.as_str()])?;
        let resumed = self.resume_rest(saved, expect, now, target, &staging);
        if resumed.is_err() {
            self.take_back_resume(saved, expect, now, target);
        }
        resumed
    }

    /// Everything after the files are on disk.
    fn resume_rest(
        &self,
        saved: &SavedOperation,
        expect: &HeadRef,
        now: &Oid,
        target: &Oid,
        staging: &Path,
    ) -> Result<()> {
        // Checking out converts line endings and runs filters: what was on
        // disk may have been different.
        let paths: Vec<PathBuf> = saved.files.iter().map(|file| file.path.clone()).collect();
        let written = self.back_up_files(&paths)?;
        for file in saved.files.iter().filter(|file| file.blob.is_some()) {
            let same = written.iter().any(|now| {
                now.path == file.path
                    && now.blob == file.blob
                    && now.executable == file.executable
                    && now.link == file.link
            });
            if !same {
                self.restore_file(file)?;
            }
        }
        self.git().run(
            &self
                .git()
                .command(["update-index", "-z", "--index-info"])
                .cwd(self.root())
                .stdin(saved.entries.clone()),
        )?;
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
            let (from, to) = (staging.join(name), self.git_dir().join(name));
            if from.exists() {
                std::fs::rename(&from, &to).map_err(|source| Error::Io { path: to, source })?;
            }
        }
        // Git reads the files again, or they would look changed.
        self.run_git_unchecked(["update-index", "-q", "--refresh"])?;
        Ok(())
    }

    /// Goes back to how the abort left things, as far as that works: Git
    /// keeps a file that isn't as it was written.
    fn take_back_resume(&self, saved: &SavedOperation, expect: &HeadRef, now: &Oid, target: &Oid) {
        for (name, _) in &saved.state {
            let first = name
                .components()
                .next()
                .map(|part| self.git_dir().join(part));
            if let Some(path) = first {
                let _ = std::fs::remove_dir_all(&path);
                let _ = std::fs::remove_file(&path);
            }
        }
        for (name, _) in &saved.refs {
            let _ = self.run_git(["update-ref", "--no-deref", "-d", name.as_str()]);
        }
        let reason = "bonsai: undo abort failed";
        let _ = match (&saved.head, expect) {
            (HeadRef::Detached(_), HeadRef::Branch(name, _)) => {
                let name = format!("refs/heads/{name}");
                self.run_git(["symbolic-ref", "-m", reason, "HEAD", name.as_str()])
            }
            _ => self.run_git([
                "update-ref",
                "-m",
                reason,
                "HEAD",
                now.as_str(),
                target.as_str(),
            ]),
        };
        let _ = self
            .run_git(["read-tree", saved.tree.as_str()])
            .and_then(|_| self.run_git_unchecked(["update-index", "-q", "--refresh"]))
            .and_then(|_| {
                self.run_git(["read-tree", "-m", "-u", saved.tree.as_str(), now.as_str()])
            });
    }
}

/// A temporary file or folder, deleted when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The step that brings `saved` back, after the abort left `after`.
#[must_use]
pub fn undo_abort(saved: SavedOperation, after: &RefState) -> Option<UndoStep> {
    if after.busy {
        return None;
    }
    // A cherry-pick's abort goes back on the same branch; a rebase's goes
    // from a detached commit to the branch.
    let same = match &saved.head {
        HeadRef::Branch(name, _) => after.head.branch() == Some(name),
        HeadRef::Detached(_) => true,
    };
    same.then(|| UndoStep::ResumeOperation {
        saved: Box::new(saved),
        expect: after.head.clone(),
    })
}

fn split(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
}

/// Each `<mode> <object> <stage>\t<path>` of `list`, which ends in a NUL,
/// with its path.
fn entries_of(list: &[u8]) -> impl Iterator<Item = (PathBuf, &[u8])> {
    list.split_inclusive(|byte| *byte == 0).filter_map(|entry| {
        let tab = entry.iter().position(|byte| *byte == b'\t')?;
        Some((path_from_bytes(&entry[tab + 1..entry.len() - 1]), entry))
    })
}
