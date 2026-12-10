//! How much room a repository's objects take, and packing them tighter
//! (`git gc`).

use std::path::{Path, PathBuf};

use crate::{Repository, Result};

/// Why Bonsai won't let go of the recovery history right now: deleting
/// every unreachable object at once is only safe while nothing else needs
/// them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FreeHistoryBlocker {
    /// A rebase, merge, cherry-pick, revert or bisect is paused in the
    /// worktree at this path: the commits and autostash it goes back to
    /// are often in no branch.
    Paused(PathBuf),
    /// A Git command looks to be running in the worktree at `worktree`:
    /// it holds `lock`, and the objects it writes aren't in a branch yet.
    Busy { worktree: PathBuf, lock: PathBuf },
    /// A worktree whose folder is gone still has a paused operation or a
    /// lock file in its Git folder.
    MissingWorktree(PathBuf),
}

impl std::fmt::Display for FreeHistoryBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Paused(path) => write!(
                f,
                "A rebase, merge, cherry-pick, revert or bisect is paused in {}. Finish or cancel it first.",
                path.display()
            ),
            Self::Busy { worktree, lock } => write!(
                f,
                "A Git command seems to be running in {}. Try again once it's done. If nothing is running, a command that crashed left {} behind: delete it.",
                worktree.display(),
                lock.display()
            ),
            Self::MissingWorktree(path) => write!(
                f,
                "The folder of a worktree is missing: {}. Remove that worktree first.",
                path.display()
            ),
        }
    }
}

/// State Git leaves in a worktree's git dir while an operation is paused.
const PAUSED: [&str; 8] = [
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "MERGE_HEAD",
    "MERGE_AUTOSTASH",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_START",
];

/// Lock files a running Git command holds in a worktree's git dir.
const LOCKS: [&str; 2] = ["index.lock", "HEAD.lock"];

/// Lock files in the shared Git folder.
const SHARED_LOCKS: [&str; 2] = ["packed-refs.lock", "shallow.lock"];

/// What `git count-objects -v` reports, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageStats {
    /// Objects stored one per file.
    pub loose_objects: u64,
    pub loose_bytes: u64,
    /// Objects in pack files.
    pub packed_objects: u64,
    pub packs: u64,
    pub pack_bytes: u64,
    /// Loose objects that are already in a pack.
    pub prunable_objects: u64,
    pub garbage_bytes: u64,
    /// Whether Git can tell which files each commit changed without
    /// opening it (a commit-graph with changed-path filters), which makes
    /// a file's history and blame faster.
    pub path_index: PathIndex,
}

/// The file history index: see [`StorageStats::path_index`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PathIndex {
    Built,
    #[default]
    Missing,
    /// Git keeps none here, and writes none when asked: a shallow clone,
    /// `core.commitGraph=false`, grafts, or no commits yet.
    Unavailable,
}

impl StorageStats {
    /// Everything the object store takes.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.loose_bytes + self.pack_bytes + self.garbage_bytes
    }

    /// Whether packing would likely help: loose objects, or more than one
    /// pack.
    #[must_use]
    pub fn worth_optimizing(&self) -> bool {
        self.loose_objects > 0
            || self.packs > 1
            || self.garbage_bytes > 0
            || self.path_index == PathIndex::Missing
    }
}

/// Whether a commit-graph file has the changed-path filter chunks: its
/// chunk table follows the 8-byte header, 12 bytes an entry. Reads only
/// those, since the file can be hundreds of megabytes.
fn graph_file_has_path_filters(path: &std::path::Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 8];
    if file.read_exact(&mut header).is_err() || &header[..4] != b"CGPH" {
        return false;
    }
    let mut table = vec![0u8; usize::from(header[6]) * 12];
    if file.read_exact(&mut table).is_err() {
        return false;
    }
    table
        .as_chunks::<12>()
        .0
        .iter()
        .any(|entry| &entry[..4] == b"BIDX")
}

/// Reads `git count-objects -v`, whose sizes are in KiB.
#[must_use]
pub fn parse_count_objects(text: &str) -> StorageStats {
    let mut stats = StorageStats::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Ok(value) = value.trim().parse::<u64>() else {
            continue;
        };
        match key.trim() {
            "count" => stats.loose_objects = value,
            "size" => stats.loose_bytes = value * 1024,
            "in-pack" => stats.packed_objects = value,
            "packs" => stats.packs = value,
            "size-pack" => stats.pack_bytes = value * 1024,
            "prune-packable" => stats.prunable_objects = value,
            "size-garbage" => stats.garbage_bytes = value * 1024,
            _ => {}
        }
    }
    stats
}

impl Repository {
    /// How much room the object store takes.
    pub fn storage_stats(&self) -> Result<StorageStats> {
        let git = self.git();
        let output = git.run(&git.command(["count-objects", "-v"]).cwd(self.root()))?;
        let mut stats = parse_count_objects(&output.stdout_lossy());
        stats.path_index = if self.has_path_index() {
            PathIndex::Built
        } else if self.commit_graph_unavailable() {
            PathIndex::Unavailable
        } else {
            PathIndex::Missing
        };
        Ok(stats)
    }

    /// Packs loose objects, merges packs and removes unreachable objects
    /// older than Git's grace period, with `git gc`. `thorough` also
    /// recomputes deltas (`--aggressive`), which is slower but smaller.
    /// Then writes the commit-graph with changed-path filters, which `gc`
    /// leaves out, so file history and blame skip commits that didn't
    /// touch the file.
    pub fn optimize(&self, thorough: bool) -> Result<()> {
        self.pack(thorough, None)
    }

    /// Lets go of Git's recovery history now, rather than in about a
    /// month, then optimizes with nothing kept back: commits reset or
    /// rebased away, deleted branches and dropped stashes are deleted for
    /// good, so Recover Lost Commits and undo can't bring them back.
    ///
    /// Only the recovery entries no branch still reaches go (the
    /// unreachable ones of `git reflog expire`), in every worktree, so
    /// `git switch -` and the like keep working. Settings that keep a
    /// ref's entries longer (`gc.<pattern>.reflogExpireUnreachable`) are
    /// respected; a plain `gc.reflogExpireUnreachable` is overridden. The
    /// stash list is a reflog too: Git never expires it unless a
    /// `gc.<pattern>` setting matches `refs/stash`, and then it keeps
    /// what that setting says, as `git gc` would. The `-c` settings below
    /// say the same for a Git that doesn't.
    ///
    /// Refuses while an operation is paused or a Git command seems to be
    /// running in any worktree ([`Self::free_history_blocker`]): what they
    /// need may be in no branch, and every unreachable object goes at once.
    pub fn free_recovery_history(&self, thorough: bool) -> Result<()> {
        // Objects another Git writes from here on aren't in a branch yet
        // either: only older ones go. (A grace period instead would keep
        // everything a recent repack touched.)
        let cutoff = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        if let Some(blocker) = self.free_history_blocker() {
            return Err(crate::Error::Refused(blocker.to_string()));
        }
        // Local history snapshots are recovery history too.
        self.forget_local_history(&[])?;
        let git = self.git();
        git.run(
            &git.command([
                "-c",
                "gc.reflogExpireUnreachable=now",
                "-c",
                "gc.refs/stash.reflogExpire=never",
                "-c",
                "gc.refs/stash.reflogExpireUnreachable=never",
                "reflog",
                "expire",
                "--all",
            ])
            .cwd(self.root()),
        )?;
        self.pack(thorough, Some(cutoff))
    }

    /// What stops [`Self::free_recovery_history`] now, in any worktree.
    #[must_use]
    pub fn free_history_blocker(&self) -> Option<FreeHistoryBlocker> {
        let common = self.common_dir();
        let common = std::fs::canonicalize(&common).unwrap_or(common);
        // The main worktree's git dir is the shared one: shown as its
        // folder when it's a `.git` in one, else as itself (a bare
        // repository, a submodule's or a separate Git folder).
        let main = if common.file_name().is_some_and(|name| name == ".git") {
            common
                .parent()
                .map_or_else(|| common.clone(), Path::to_path_buf)
        } else {
            common.clone()
        };
        let mut dirs: Vec<(PathBuf, PathBuf)> = vec![(common.clone(), main)];
        // Each linked worktree has its own under worktrees/, whose gitdir
        // file names the worktree's `.git` file, relative to it or not.
        if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
            for entry in entries.flatten() {
                let dir = entry.path();
                let shown = std::fs::read_to_string(dir.join("gitdir"))
                    .ok()
                    .map(|text| dir.join(text.trim_end_matches(['\n', '\r'])))
                    .and_then(|file| file.parent().map(Path::to_path_buf))
                    .map_or_else(
                        || dir.clone(),
                        |path| std::fs::canonicalize(&path).unwrap_or(path),
                    );
                dirs.push((dir, shown));
            }
        }
        let found = |dir: &Path, shown: &Path, blocker: FreeHistoryBlocker| {
            if shown.exists() || *dir == common {
                blocker
            } else {
                FreeHistoryBlocker::MissingWorktree(shown.to_path_buf())
            }
        };
        for (dir, shown) in &dirs {
            if PAUSED.iter().any(|name| dir.join(name).exists()) {
                return Some(found(dir, shown, FreeHistoryBlocker::Paused(shown.clone())));
            }
        }
        for (dir, shown) in &dirs {
            if let Some(lock) = LOCKS
                .iter()
                .map(|name| dir.join(name))
                .find(|lock| lock.exists())
            {
                let busy = FreeHistoryBlocker::Busy {
                    worktree: shown.clone(),
                    lock,
                };
                return Some(found(dir, shown, busy));
            }
        }
        SHARED_LOCKS
            .iter()
            .map(|name| common.join(name))
            .find(|lock| lock.exists())
            .map(|lock| FreeHistoryBlocker::Busy {
                worktree: dirs[0].1.clone(),
                lock,
            })
    }

    /// `git gc`, deleting the unreachable objects older than `prune_before`
    /// (seconds since 1970) when given, rather than only ones older than
    /// Git's grace period, then the commit-graph.
    fn pack(&self, thorough: bool, prune_before: Option<u64>) -> Result<()> {
        let git = self.git();
        let prune = prune_before.map(|seconds| format!("--prune=@{seconds}"));
        // The graph is written below, with the filters, so not twice.
        let mut args = vec!["-c", "gc.writeCommitGraph=false"];
        // A reachability bitmap makes Where the Room Goes exact and quick,
        // and pushes count faster. Git writes one only for bare
        // repositories unless told; a choice in the config stands.
        if self.wants_bitmap() {
            args.extend(["-c", "repack.writeBitmaps=true"]);
        }
        args.extend(["gc", "--quiet"]);
        if let Some(prune) = &prune {
            args.push(prune);
        }
        if thorough {
            args.push("--aggressive");
        }
        git.run(&git.command(args).cwd(self.root()))?;
        // Best effort: the packing is done, and a locked graph (another
        // Git writing it) or a repository Git keeps none for shouldn't
        // undo that. The stats say whether it was built.
        let _ = git.run(
            &git.command(["commit-graph", "write", "--reachable", "--changed-paths"])
                .cwd(self.root()),
        );
        Ok(())
    }

    /// Whether Optimize should write a reachability bitmap: nobody chose
    /// either way (`repack.writeBitmaps`, or its old name
    /// `pack.writeBitmaps`), every object is in this repository (no
    /// alternates, not a partial or shallow clone), and no pack is kept
    /// (`.keep`): told to write one, Git would copy kept packs' objects.
    fn wants_bitmap(&self) -> bool {
        let git = self.git();
        let chosen = ["repack.writeBitmaps", "pack.writeBitmaps"]
            .iter()
            .any(|key| {
                git.run_unchecked(&git.command(["config", "--get", key]).cwd(self.root()))
                    .is_ok_and(|output| output.status.success())
            });
        let path = |name: &str| {
            git.run(
                &git.command(["rev-parse", "--git-path", name])
                    .cwd(self.root()),
            )
            .ok()
            .map(|output| self.root().join(output.stdout_lossy().trim()))
        };
        let alternates = path("objects/info/alternates").is_none_or(|path| path.exists());
        let kept = path("objects/pack").is_none_or(|packs| {
            std::fs::read_dir(packs).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.path().extension().is_some_and(|e| e == "keep"))
            })
        });
        !chosen
            && !alternates
            && !kept
            && !self.is_partial().unwrap_or(true)
            && !self.is_shallow().unwrap_or(true)
    }

    /// Whether Git keeps no commit-graph here and writes none when asked,
    /// without saying so: shallow, turned off, grafts, or no commits.
    fn commit_graph_unavailable(&self) -> bool {
        let git = self.git();
        let read = |args: &[&str]| {
            git.run_unchecked(&git.command(args.iter().copied()).cwd(self.root()))
                .map_or_default(|output| output.stdout_lossy().trim().to_owned())
        };
        if self.is_shallow().unwrap_or(false)
            || read(&["config", "--bool", "core.commitGraph"]) == "false"
            || read(&["rev-list", "-n", "1", "--all"]).is_empty()
        {
            return true;
        }
        let grafts = read(&["rev-parse", "--git-path", "info/grafts"]);
        std::fs::metadata(self.root().join(grafts)).is_ok_and(|m| m.len() > 0)
    }

    /// Whether every commit-graph file has changed-path filters: the one
    /// file, or each in a split chain.
    fn has_path_index(&self) -> bool {
        let git = self.git();
        let Ok(output) = git.run(
            &git.command(["rev-parse", "--git-path", "objects/info"])
                .cwd(self.root()),
        ) else {
            return false;
        };
        let info = self.root().join(output.stdout_lossy().trim());
        let single = info.join("commit-graph");
        if single.exists() {
            return graph_file_has_path_filters(&single);
        }
        let chain = info.join("commit-graphs");
        let Ok(list) = std::fs::read_to_string(chain.join("commit-graph-chain")) else {
            return false;
        };
        // Layers that live in an alternate's object store (a shared
        // clone) aren't checked.
        let local: Vec<std::path::PathBuf> = list
            .lines()
            .map(str::trim)
            .filter(|hash| !hash.is_empty())
            .map(|hash| chain.join(format!("graph-{hash}.graph")))
            .filter(|path| path.exists())
            .collect();
        !local.is_empty() && local.iter().all(|path| graph_file_has_path_filters(path))
    }
}

/// What `git fsck` found: see [`Repository::check_objects`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObjectCheck {
    /// Missing or corrupt objects and broken links, as Git words them. Empty
    /// when nothing is damaged.
    pub problems: Vec<String>,
    /// Objects that are intact but malformed, such as a commit with no
    /// author: they're part of the history, so every clone has them.
    pub malformed: Vec<String>,
    /// Lines left out past the limit kept of each kind.
    pub more: usize,
    /// Oddities Git tolerates, such as a malformed date in an old commit.
    pub warnings: Vec<String>,
}

/// At most this many lines of each kind are kept.
const CHECK_LINES: usize = 200;

/// `error in commit <oid>: missingAuthor: …`: Git read the object fine,
/// but it breaks a format rule.
fn is_malformed(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("error in ") else {
        return false;
    };
    let mut words = rest.splitn(3, ' ');
    matches!(words.next(), Some("commit" | "tree" | "tag" | "blob"))
        && words.next().is_some_and(|oid| {
            oid.trim_end_matches(':')
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        })
        && words.next().is_some_and(|message| message.contains(':'))
}

/// Sorts `git fsck --no-dangling --no-progress` output into problems and
/// warnings. `failed` is whether fsck exited with an error.
#[must_use]
pub fn parse_fsck(text: &str, failed: bool) -> ObjectCheck {
    let mut check = ObjectCheck::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let lower = line.to_ascii_lowercase();
        // A broken link's target comes on a line of its own.
        if lower.starts_with("to ")
            && let Some(last) = check.problems.last_mut()
            && last.starts_with("broken link")
        {
            last.push(' ');
            last.push_str(&line);
            continue;
        }
        // Not damage: notes about an unborn HEAD, progress, unreachable
        // leftovers.
        if lower.starts_with("notice:")
            || lower.starts_with("checking ")
            || lower.starts_with("dangling ")
            || lower.starts_with("unreachable ")
        {
            continue;
        }
        let list = if lower.starts_with("warning") {
            &mut check.warnings
        } else if is_malformed(&lower) {
            &mut check.malformed
        } else {
            &mut check.problems
        };
        // Git repeats itself about one bad object.
        if list.contains(&line) {
            continue;
        }
        if list.len() < CHECK_LINES {
            list.push(line);
        } else {
            check.more += 1;
        }
    }
    // An error with nothing recognizable printed is still damage.
    if failed && check.problems.is_empty() && check.malformed.is_empty() {
        check
            .problems
            .push("git fsck reported an error without saying more.".to_owned());
    }
    check
}

impl Repository {
    /// Reads every object and follows every link, to find missing or
    /// corrupt objects, as after a disk error or an interrupted copy
    /// (`git fsck`). Leftover objects nothing points to aren't damage, so
    /// they aren't reported. Reads the whole object store, so it can take
    /// a while.
    ///
    /// # Errors
    /// When Git can't be run, or it was cancelled.
    pub fn check_objects(&self, cancel: Option<crate::CancelToken>) -> Result<ObjectCheck> {
        let git = self.git();
        // Its words are matched, so keep them in English.
        let mut command = git
            .command(["fsck", "--no-dangling", "--no-progress"])
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .cwd(self.root());
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        let output = git.run_unchecked(&command)?;
        let text = format!(
            "{}\n{}",
            output.stdout_lossy(),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(parse_fsck(&text, !output.status.success()))
    }
}
