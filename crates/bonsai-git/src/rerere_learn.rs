//! Teaching rerere the conflicts past merges already resolved, the way
//! Git's `contrib/rerere-train.sh` does, but in a scratch worktree so the
//! user's own files, branch and any merge in progress are left alone.

use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Mutex,
};

use crate::{CancelToken, Error, Git, Repository, Result, scratch_objects::ScratchObjects};

/// How many merges, newest first, [`Repository::learn_resolutions`] looks
/// at by default.
pub const LEARN_FROM_MERGES: usize = 500;

/// What scratch worktrees are named, with the process ID and a counter.
const SCRATCH: &str = "bonsai-rerere-learn";

/// What [`Repository::learn_resolutions`] got through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LearnedResolutions {
    /// Merges looked at.
    pub merges: usize,
    /// Of those, merges whose parents conflict when merged again.
    pub conflicted: usize,
    /// Merges that taught Git at least one new resolution.
    pub taught_by: usize,
    /// Resolutions Git recorded.
    pub learned: usize,
    /// Conflicts Git already knew how to resolve.
    pub already_known: usize,
    /// Conflicted files Git couldn't learn from: binary, deleted on one
    /// side, renamed both ways, a symlink or submodule, or committed with
    /// conflict markers still in them.
    pub left_out: usize,
    /// Merges that couldn't be replayed, such as for content a partial
    /// or shallow clone doesn't have.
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

/// Repositories (by common directory) being learned from in this process.
static RUNNING: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// Holds a repository's place in [`RUNNING`].
struct Running(PathBuf);

impl Running {
    fn claim(dir: PathBuf) -> Result<Self> {
        let mut running = RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !running.get_or_insert_with(HashSet::new).insert(dir.clone()) {
            return Err(Error::Refused(
                "Bonsai is already learning from this repository's merges.".to_owned(),
            ));
        }
        Ok(Self(dir))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(running) = running.as_mut() {
            running.remove(&self.0);
        }
    }
}

/// A conflict left in a committed file: an opening marker line followed,
/// later, by a closing one.
fn has_markers(bytes: &[u8]) -> bool {
    let mut lines = bytes.split(|&b| b == b'\n');
    lines.any(|line| line.starts_with(b"<<<<<<< ") || line == b"<<<<<<<")
        && lines.any(|line| line.starts_with(b">>>>>>> ") || line == b">>>>>>>")
}

/// `git` with `config` added after any config it already sets through the
/// environment.
pub(crate) fn with_config(git: Git, config: &[(&str, OsString)]) -> Git {
    let count = git
        .env_var("GIT_CONFIG_COUNT")
        .and_then(|count| count.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut git = git.with_env("GIT_CONFIG_COUNT", (count + config.len()).to_string());
    for (i, (key, value)) in config.iter().enumerate() {
        git = git
            .with_env(format!("GIT_CONFIG_KEY_{}", count + i), *key)
            .with_env(format!("GIT_CONFIG_VALUE_{}", count + i), value.clone());
    }
    git
}

/// The file in a scratch worktree's admin folder that says Bonsai made it.
const MARKER: &str = "bonsai-rerere-learn";

/// Whether the process with ID `pid` may still be running: only a clear
/// "no such process" says it isn't.
pub(crate) fn alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .env("LC_ALL", "C")
        .output()
        .map_or(true, |output| {
            output.status.success()
                || !String::from_utf8_lossy(&output.stderr)
                    .to_ascii_lowercase()
                    .contains("no such process")
        })
}

/// How merging a merge's parents again went.
enum Replay {
    Clean,
    Conflicted {
        learned: usize,
        already_known: usize,
        left_out: usize,
    },
    Failed,
}

/// Unregisters and deletes the scratch worktree when dropped.
struct Scratch<'a> {
    repository: &'a Repository,
    git: Git,
    cancel: CancelToken,
    place: PathBuf,
    hooks: PathBuf,
    /// Its folder in the repository's Git directory, once made.
    admin: Option<PathBuf>,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        if let Some(admin) = &self.admin {
            let git = self.repository.git().without_log();
            let _ = git.run(
                &git.command([
                    "worktree".as_ref(),
                    "remove".as_ref(),
                    "--force".as_ref(),
                    self.place.as_os_str(),
                ])
                .cwd(self.repository.root()),
            );
            // Only this worktree's entry, should removing it have failed.
            let _ = std::fs::remove_dir_all(admin);
        }
        let _ = std::fs::remove_dir_all(&self.place);
        let _ = std::fs::remove_dir_all(&self.hooks);
    }
}

impl Scratch<'_> {
    fn run(&self, args: &[&str]) -> Result<crate::Output> {
        self.git.run_unchecked(
            &self
                .git
                .command(args)
                .cwd(&self.place)
                .cancel(self.cancel.clone()),
        )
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
        let admin = PathBuf::from(
            self.git
                .run(
                    &self
                        .git
                        .command(["rev-parse", "--absolute-git-dir"])
                        .cwd(&self.place),
                )?
                .stdout_lossy()
                .trim(),
        );
        self.admin = Some(admin.clone());
        let info = admin.join("info");
        let io = |source| Error::Io {
            path: info.clone(),
            source,
        };
        std::fs::create_dir_all(&info).map_err(io)?;
        std::fs::write(admin.join(MARKER), b"").map_err(|source| Error::Io {
            path: admin.join(MARKER),
            source,
        })?;
        // A pattern no path matches.
        std::fs::write(info.join("sparse-checkout"), "/.bonsai-no-files\n").map_err(io)
    }

    fn replay(&self, merge: &str, ours: &str, theirs: &str) -> Replay {
        self.replay_inner(merge, ours, theirs)
            .unwrap_or(Replay::Failed)
    }

    /// Merges `merge`'s second parent into its first again, then puts the
    /// merge's own version of each conflicted file in place, so rerere
    /// records both sides of the conflict and how it was resolved.
    fn replay_inner(&self, merge: &str, ours: &str, theirs: &str) -> Option<Replay> {
        let _ = self.run(&["rerere", "clear"]);
        if !self
            .run(&["reset", "-q", "--hard", ours])
            .ok()?
            .status
            .success()
        {
            return None;
        }
        let _ = self.run(&["clean", "-fdxq"]);
        // Not quiet: Git says which conflicts it resolved from memory.
        let merged = self
            .run(&["merge", "--no-commit", "--no-ff", theirs])
            .ok()?;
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
        let already_known = String::from_utf8_lossy(&merged.stderr)
            .lines()
            .filter(|line| line.starts_with("Resolved '") && line.ends_with("previous resolution."))
            .count();
        if paths.is_empty() && already_known == 0 {
            return Some(Replay::Clean);
        }
        for path in &paths {
            self.put_resolution(merge, path);
        }
        // A checkout cut short could be recorded as the resolution.
        if self.cancel.is_cancelled() {
            return None;
        }
        let recorded = self.run(&["rerere"]).ok();
        let learned = recorded.map_or(0, |output| {
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .filter(|line| line.starts_with("Recorded resolution for '"))
                .count()
        });
        let _ = self.run(&["rerere", "clear"]);
        Some(Replay::Conflicted {
            learned,
            already_known,
            // Ones Git resolved from memory are still listed as unmerged.
            left_out: paths.len().saturating_sub(learned + already_known),
        })
    }

    /// Puts `merge`'s version of the conflicted file at `path` in place of
    /// the conflict, when it is a regular file with no conflict markers
    /// left in it.
    fn put_resolution(&self, merge: &str, path: &str) {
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
        let Some(oid) = blob else {
            return;
        };
        let raw = self.run(&["cat-file", "blob", &oid]).ok();
        if raw.is_none_or(|raw| !raw.status.success() || has_markers(&raw.stdout)) {
            return;
        }
        // Checkout writes it as the conflict was written, line endings
        // and all, with attributes from the index (this tree has no
        // `.gitattributes` checked out). Rerere still records the file once
        // it's no longer unmerged.
        let file = self.place.join(path);
        if std::fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
            let _ = self.run(&[
                "--literal-pathspecs",
                "checkout",
                "-q",
                "--ignore-skip-worktree-bits",
                merge,
                "--",
                path,
            ]);
        }
    }
}

impl Repository {
    /// Removes scratch worktrees an earlier run left when Bonsai quit or
    /// crashed in the middle.
    fn sweep_learn_worktrees(&self) {
        let Ok(entries) = std::fs::read_dir(self.common_dir().join("worktrees")) else {
            return;
        };
        let temp = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // `<prefix>-<pid>-<n>-<nanos>`, and nothing else.
            let fields: Vec<&str> = name
                .strip_prefix(SCRATCH)
                .and_then(|rest| rest.strip_prefix('-'))
                .map_or_default(|rest| rest.split('-').collect());
            let Some(pid) = fields
                .first()
                .and_then(|pid| pid.parse::<u32>().ok())
                .filter(|_| {
                    fields.len() == 3
                        && fields.iter().all(|f| f.bytes().all(|b| b.is_ascii_digit()))
                })
            else {
                continue;
            };
            // Bonsai's mark, and a folder in the temporary folder.
            if !entry.path().join(MARKER).is_file() || alive(pid) {
                continue;
            }
            let Some(place) = std::fs::read_to_string(entry.path().join("gitdir"))
                .ok()
                .and_then(|gitdir| Path::new(gitdir.trim()).parent().map(Path::to_path_buf))
                .filter(|place| {
                    name_of(place) == name
                        && place.parent().is_some_and(|parent| {
                            parent.canonicalize().is_ok_and(|parent| parent == temp)
                                || parent == std::env::temp_dir()
                        })
                })
            else {
                continue;
            };
            let _ = std::fs::remove_dir_all(place.with_file_name(format!("{name}-hooks")));
            let _ = std::fs::remove_dir_all(&place);
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }

    /// Teaches rerere the conflicts the last `limit` merges on the current
    /// branch resolved: each merge whose parents conflict is merged again
    /// in a scratch worktree, and its committed result recorded as the
    /// resolution, so the same conflicts resolve themselves next time
    /// (once rerere is on). Nothing here changes but Git's rerere cache.
    /// Merges made with `-s ours`, which kept the first parent's files
    /// whole, aren't learned from. `progress` hears after each merge;
    /// `cancel` stops the merge in hand.
    ///
    /// # Errors
    /// When the branch has no commits yet, a run is already going here,
    /// or Git can't list the merges or make the scratch worktree.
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
        let common = self.common_dir();
        let _running = Running::claim(common.canonicalize().unwrap_or(common))?;
        self.sweep_learn_worktrees();
        // Each merge, its tree and its parents.
        let listed = git.run(
            &git.command([
                "log".to_owned(),
                "--no-show-signature".to_owned(),
                "--no-color".to_owned(),
                "--encoding=UTF-8".to_owned(),
                "--merges".to_owned(),
                "--format=%H %T %P".to_owned(),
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
        let mut learned = LearnedResolutions {
            merges: merges.len(),
            ..LearnedResolutions::default()
        };
        // What the replayed merges write goes here, not in the repository.
        let objects = ScratchObjects::new(self, &git)?;
        let unique = crate::rebase::scratch_name(SCRATCH);
        let hooks = std::env::temp_dir().join(format!("{unique}-hooks"));
        std::fs::create_dir_all(&hooks).map_err(|source| Error::Io {
            path: hooks.clone(),
            source,
        })?;
        let configured = with_config(
            objects.on(git.clone()),
            &[
                ("core.hooksPath", hooks.clone().into_os_string()),
                ("core.sparseCheckout", "true".into()),
                ("core.sparseCheckoutCone", "false".into()),
                ("core.fsmonitor", "false".into()),
                ("core.untrackedCache", "false".into()),
                ("rerere.enabled", "true".into()),
                ("rerere.autoUpdate", "false".into()),
                ("merge.verifySignatures", "false".into()),
                ("merge.autoStash", "false".into()),
                ("submodule.recurse", "false".into()),
                ("gc.auto", "0".into()),
                ("credential.interactive", "never".into()),
            ],
        )
        .with_env("GIT_LFS_SKIP_SMUDGE", "1")
        .with_env("GIT_NO_LAZY_FETCH", "1")
        .with_env("GIT_TERMINAL_PROMPT", "0")
        .with_env("GCM_INTERACTIVE", "never")
        .with_env("GIT_COMMITTER_NAME", "Bonsai")
        .with_env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
        .with_env("GIT_AUTHOR_NAME", "Bonsai")
        .with_env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
        .with_env("LC_ALL", "C");
        let mut scratch = Scratch {
            repository: self,
            git: configured,
            cancel: cancel.clone(),
            place: std::env::temp_dir().join(&unique),
            hooks,
            admin: None,
        };
        let mut checked = 0;
        for (done, merge) in merges.iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            // Octopus merges can't conflict: Git refuses those. One whose
            // tree is its first parent's was made with `-s ours`, which
            // isn't how its conflicts were resolved.
            if let [oid, tree, ours, theirs] = merge.as_slice()
                && git
                    .run(
                        &git.command(["rev-parse", &format!("{ours}^{{tree}}")])
                            .cwd(self.root()),
                    )
                    .is_ok_and(|output| output.stdout_lossy().trim() != tree)
            {
                // A quick trial merge first, which touches no files.
                let clean = self
                    .merge_preview(ours, theirs)
                    .is_ok_and(|preview| preview.conflicts.is_empty());
                if !clean {
                    if scratch.admin.is_none() {
                        scratch.add(ours)?;
                    }
                    match scratch.replay(oid, ours, theirs) {
                        Replay::Conflicted {
                            learned: new,
                            already_known,
                            left_out,
                        } => {
                            learned.conflicted += 1;
                            learned.learned += new;
                            learned.already_known += already_known;
                            learned.left_out += left_out;
                            if new > 0 {
                                learned.taught_by += 1;
                            }
                        }
                        Replay::Clean => {}
                        Replay::Failed if cancel.is_cancelled() => {}
                        Replay::Failed => learned.failed += 1,
                    }
                }
            }
            checked = done + 1;
            progress(LearnProgress {
                done: done + 1,
                total: merges.len(),
                learned: learned.learned,
            });
        }
        learned.cancelled = cancel.is_cancelled();
        if learned.cancelled {
            learned.merges = checked;
        }
        drop(scratch);
        drop(objects);
        Ok(learned)
    }
}

/// A path's last component.
fn name_of(path: &Path) -> String {
    path.file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned())
}
