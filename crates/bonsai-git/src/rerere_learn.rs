//! Teaching rerere the conflicts past merges already resolved, the way
//! Git's `contrib/rerere-train.sh` does, but in a scratch worktree so the
//! user's own files, branch and any merge in progress are left alone.

use std::{ffi::OsString, path::PathBuf};

use crate::{CancelToken, Error, Repository, Result};

/// How many merges, newest first, [`Repository::learn_resolutions`] looks
/// at by default.
pub const LEARN_FROM_MERGES: usize = 500;

/// What [`Repository::learn_resolutions`] got through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LearnedResolutions {
    /// Merges looked at.
    pub merges: usize,
    /// Of those, merges whose parents conflict when merged again.
    pub conflicted: usize,
    /// Merges that taught Git at least one new resolution.
    pub taught_by: usize,
    /// New resolutions Git remembers now.
    pub learned: usize,
    /// Conflicted files left out: binary, kept as a symlink, deleted, or
    /// committed with conflict markers still in them.
    pub left_out: usize,
    /// Merges that couldn't be replayed, such as for content a partial
    /// clone hasn't fetched.
    pub failed: usize,
    /// Stopped before the end.
    pub cancelled: bool,
}

/// How far [`Repository::learn_resolutions`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LearnProgress {
    pub done: usize,
    pub total: usize,
    pub learned: usize,
}

/// A conflict marker at the start of a line: the merge's file still has
/// one, so it isn't a resolution.
fn has_markers(bytes: &[u8]) -> bool {
    bytes.split(|&b| b == b'\n').any(|line| {
        line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> ") || line == b"======="
    })
}

/// How merging a merge's parents again went.
enum Replay {
    Clean,
    Conflicted { left_out: usize },
    Failed,
}

/// Unregisters and deletes the scratch worktree when dropped.
struct Scratch<'a> {
    repository: &'a Repository,
    git: crate::Git,
    place: PathBuf,
    hooks: PathBuf,
    added: bool,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        if self.added {
            let git = self.repository.git();
            let _ = git.run(
                &git.command([
                    "worktree".as_ref(),
                    "remove".as_ref(),
                    "--force".as_ref(),
                    self.place.as_os_str(),
                ])
                .cwd(self.repository.root()),
            );
        }
        let _ = std::fs::remove_dir_all(&self.place);
        let _ = std::fs::remove_dir_all(&self.hooks);
        if self.added {
            let git = self.repository.git();
            let _ = git.run(
                &git.command(["worktree", "prune"])
                    .cwd(self.repository.root()),
            );
        }
    }
}

impl Scratch<'_> {
    fn run(&self, args: &[&str]) -> Result<crate::Output> {
        self.git
            .run_unchecked(&self.git.command(args).cwd(&self.place))
    }

    /// Makes the worktree at `start`, checking out no files: a merge
    /// writes only the ones it conflicts in.
    fn add(&mut self, start: &str) -> Result<()> {
        self.git.run(
            &self
                .git
                .command([
                    "worktree".as_ref(),
                    "add".as_ref(),
                    "-q".as_ref(),
                    "-f".as_ref(),
                    "--no-checkout".as_ref(),
                    "--detach".as_ref(),
                    self.place.as_os_str(),
                    start.as_ref(),
                ])
                .cwd(self.repository.root()),
        )?;
        self.added = true;
        let admin = self
            .git
            .run(
                &self
                    .git
                    .command(["rev-parse", "--absolute-git-dir"])
                    .cwd(&self.place),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        let info = std::path::Path::new(&admin).join("info");
        let io = |source| Error::Io {
            path: info.clone(),
            source,
        };
        std::fs::create_dir_all(&info).map_err(io)?;
        // A pattern no path matches.
        std::fs::write(info.join("sparse-checkout"), "/.bonsai-no-files\n").map_err(io)?;
        self.git.run(
            &self
                .git
                .command(["read-tree", "-mu", "HEAD"])
                .cwd(&self.place),
        )?;
        Ok(())
    }

    /// Merges `merge`'s second parent into its first again, then puts the
    /// merge's own version of each conflicted file in place, so rerere
    /// records both sides of the conflict and how it was resolved.
    fn replay(&self, merge: &str, ours: &str, theirs: &str) -> Replay {
        self.replay_inner(merge, ours, theirs)
            .unwrap_or(Replay::Failed)
    }

    fn replay_inner(&self, merge: &str, ours: &str, theirs: &str) -> Option<Replay> {
        let _ = self.run(&["rerere", "clear"]);
        let reset = self.run(&["reset", "-q", "--hard", ours]).ok()?;
        if !reset.status.success() {
            return None;
        }
        let _ = self.run(&["clean", "-fdxq"]);
        let _ = self.run(&["merge", "--no-commit", "--no-ff", "-q", theirs]);
        // `--no-commit` stops even a clean merge here: without it, Git
        // refused.
        if !self
            .run(&["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .ok()?
            .status
            .success()
        {
            return None;
        }
        let unmerged = self.run(&["ls-files", "--unmerged", "-z"]).ok()?;
        let mut paths: Vec<String> = Vec::new();
        for entry in unmerged.stdout.split(|&b| b == 0) {
            let entry = String::from_utf8_lossy(entry);
            if let Some((_, path)) = entry.split_once('\t')
                && !paths.iter().any(|known| known == path)
            {
                paths.push(path.to_owned());
            }
        }
        if paths.is_empty() {
            let _ = self.run(&["merge", "--abort"]);
            return Some(Replay::Clean);
        }
        let mut left_out = 0;
        for path in &paths {
            let listed = self
                .run(&["--literal-pathspecs", "ls-tree", "-z", merge, "--", path])
                .ok()
                .map_or_default(|output| output.stdout_lossy());
            // `mode type oid\tpath`, for the file itself.
            let blob = listed.split('\0').find_map(|entry| {
                let (meta, name) = entry.split_once('\t')?;
                if name != path {
                    return None;
                }
                let mut fields = meta.split(' ');
                let mode = fields.next()?;
                let kind = fields.next()?;
                let oid = fields.next()?;
                (kind == "blob" && (mode == "100644" || mode == "100755")).then(|| oid.to_owned())
            });
            let content = blob.and_then(|oid| {
                self.run(&["cat-file", "blob", &oid])
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| output.stdout)
            });
            let Some(content) = content.filter(|bytes| !has_markers(bytes) && !bytes.contains(&0))
            else {
                left_out += 1;
                continue;
            };
            let file = self.place.join(path);
            if std::fs::symlink_metadata(&file).is_ok_and(|meta| !meta.is_file())
                || std::fs::write(&file, content).is_err()
            {
                left_out += 1;
            }
        }
        let _ = self.run(&["rerere"]);
        let _ = self.run(&["rerere", "clear"]);
        Some(Replay::Conflicted { left_out })
    }
}

impl Repository {
    /// Teaches rerere the conflicts the last `limit` merges on the current
    /// branch resolved: each merge whose parents conflict is merged again
    /// in a scratch worktree, and its committed result recorded as the
    /// resolution, so the same conflicts resolve themselves next time
    /// (once rerere is on). Nothing here changes but Git's rerere cache.
    /// `progress` hears after each merge; `cancel` stops between merges.
    ///
    /// # Errors
    /// When the branch has no commits yet, or Git can't list the merges or
    /// make the scratch worktree.
    pub fn learn_resolutions(
        &self,
        limit: usize,
        progress: &dyn Fn(LearnProgress),
        cancel: &CancelToken,
    ) -> Result<LearnedResolutions> {
        let git = self.git().without_log();
        let head = git.run_unchecked(
            &git.command(["rev-parse", "-q", "--verify", "HEAD^{commit}"])
                .cwd(self.root()),
        )?;
        if !head.status.success() {
            return Err(Error::Refused("This branch has no commits yet.".to_owned()));
        }
        let listed = git.run(
            &git.command([
                "rev-list".to_owned(),
                "--merges".to_owned(),
                "--parents".to_owned(),
                format!("--max-count={limit}"),
                "HEAD".to_owned(),
            ])
            .cwd(self.root()),
        )?;
        let merges: Vec<Vec<String>> = listed
            .stdout_lossy()
            .lines()
            .map(|line| line.split(' ').map(str::to_owned).collect())
            .collect();
        let before = self.remembered_resolution_count()?;
        let mut learned = LearnedResolutions {
            merges: merges.len(),
            ..LearnedResolutions::default()
        };
        let unique = crate::rebase::scratch_name("bonsai-rerere-learn");
        let hooks = std::env::temp_dir().join(format!("{unique}-hooks"));
        std::fs::create_dir_all(&hooks).map_err(|source| Error::Io {
            path: hooks.clone(),
            source,
        })?;
        let mut scratch = Scratch {
            repository: self,
            git: git
                .clone()
                .with_env("GIT_CONFIG_COUNT", "8")
                .with_env("GIT_CONFIG_KEY_0", "core.hooksPath")
                .with_env("GIT_CONFIG_VALUE_0", OsString::from(hooks.as_os_str()))
                .with_env("GIT_CONFIG_KEY_1", "core.sparseCheckout")
                .with_env("GIT_CONFIG_VALUE_1", "true")
                .with_env("GIT_CONFIG_KEY_2", "core.sparseCheckoutCone")
                .with_env("GIT_CONFIG_VALUE_2", "false")
                .with_env("GIT_CONFIG_KEY_3", "rerere.enabled")
                .with_env("GIT_CONFIG_VALUE_3", "true")
                .with_env("GIT_CONFIG_KEY_4", "rerere.autoUpdate")
                .with_env("GIT_CONFIG_VALUE_4", "false")
                .with_env("GIT_CONFIG_KEY_5", "merge.verifySignatures")
                .with_env("GIT_CONFIG_VALUE_5", "false")
                .with_env("GIT_CONFIG_KEY_6", "merge.autoStash")
                .with_env("GIT_CONFIG_VALUE_6", "false")
                .with_env("GIT_CONFIG_KEY_7", "submodule.recurse")
                .with_env("GIT_CONFIG_VALUE_7", "false")
                .with_env("GIT_LFS_SKIP_SMUDGE", "1")
                .with_env("GIT_NO_LAZY_FETCH", "1")
                .with_env("GIT_COMMITTER_NAME", "Bonsai")
                .with_env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
                .with_env("GIT_AUTHOR_NAME", "Bonsai")
                .with_env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
                .with_env("LC_ALL", "C"),
            place: std::env::temp_dir().join(&unique),
            hooks,
            added: false,
        };
        let mut count = before;
        for (done, merge) in merges.iter().enumerate() {
            if cancel.is_cancelled() {
                learned.cancelled = true;
                break;
            }
            // Octopus merges can't conflict: Git refuses those.
            if let [oid, ours, theirs] = merge.as_slice() {
                // A quick trial merge first, which touches no files.
                let conflicts = self
                    .merge_preview(ours, theirs)
                    .is_ok_and(|preview| preview.conflicts.is_empty());
                let conflicts = !conflicts;
                if conflicts {
                    if !scratch.added {
                        scratch.add(ours)?;
                    }
                    match scratch.replay(oid, ours, theirs) {
                        Replay::Conflicted { left_out } => {
                            learned.conflicted += 1;
                            learned.left_out += left_out;
                        }
                        Replay::Clean => {}
                        Replay::Failed => learned.failed += 1,
                    }
                    let now = self.remembered_resolution_count()?;
                    if now > count {
                        learned.taught_by += 1;
                    }
                    count = now;
                }
            }
            progress(LearnProgress {
                done: done + 1,
                total: merges.len(),
                learned: count.saturating_sub(before),
            });
        }
        learned.learned = count.saturating_sub(before);
        Ok(learned)
    }
}
