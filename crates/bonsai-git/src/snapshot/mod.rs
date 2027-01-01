//! A point-in-time read of a repository (CONTEXT.md: Snapshot).

mod refs;
mod status;
mod tracking;

use std::{collections::BTreeMap, fmt, path::PathBuf, thread};

pub(crate) use tracking::Tracked;

use crate::{Error, Repository, Result};

/// A full object ID in hex (SHA-1 or SHA-256).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Oid(String);

impl Oid {
    #[must_use]
    pub fn new(hex: impl Into<String>) -> Self {
        Self(hex.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first seven characters, for display.
    #[must_use]
    pub fn short(&self) -> &str {
        &self.0[..self.0.len().min(7)]
    }
}

/// Lets a map keyed by `Oid` be looked up by a hex string without building
/// an `Oid`. Sound because `Oid` hashes and compares as its `String`.
impl std::borrow::Borrow<str> for Oid {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Oid({})", self.short())
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Everything Bonsai shows about a repository at one moment. Views render a
/// snapshot; they never query Git directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub head: Head,
    pub changes: Vec<Change>,
    pub branches: Vec<Branch>,
    pub remote_branches: Vec<RemoteBranch>,
    pub tags: Vec<Tag>,
    pub remotes: Vec<Remote>,
    pub stashes: Vec<Stash>,
    /// Every worktree, the main one first.
    pub worktrees: Vec<crate::Worktree>,
    /// Every submodule, by path; empty without `.gitmodules`.
    pub submodules: Vec<crate::Submodule>,
    pub operation: Option<InProgress>,
    /// Paths whose conflict in the operation in progress was marked
    /// resolved, which Git can put back (its resolve-undo record).
    pub resolved_conflicts: Vec<std::path::PathBuf>,
    /// Each local branch's description (`branch.<name>.description`), by
    /// branch name.
    pub descriptions: BTreeMap<String, String>,
    /// The remote a push goes to when the branch names none of its own
    /// (`remote.pushDefault`).
    pub push_default: Option<String>,
    /// Each remote's default branch by remote name, from
    /// `refs/remotes/<remote>/HEAD`.
    pub remote_heads: BTreeMap<String, String>,
    /// Branches and tags History's graph leaves out, as full ref names
    /// (`bonsai.hide` in the repository's config).
    pub hidden: Vec<String>,
    /// Tracked files whose local changes Git skips, so they never show in
    /// [`Snapshot::changes`] (CONTEXT.md: Skipped file).
    pub skipped: Vec<PathBuf>,
    /// Git aliases (`alias.<name>` in any config Git reads), by name.
    pub aliases: BTreeMap<String, String>,
    /// Differs when a changed file was edited again, or staged again, which
    /// leaves everything else here as it was.
    pub edits: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    /// On a branch; `oid` is `None` while the branch is unborn (no commits).
    Branch {
        name: String,
        oid: Option<Oid>,
    },
    Detached {
        oid: Oid,
    },
}

/// One path that differs from HEAD (CONTEXT.md: Change).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    /// The path before a rename or copy.
    pub original_path: Option<PathBuf>,
    pub kind: ChangeKind,
    pub submodule: bool,
    /// The file's mode in the index and in the work tree as Git sees it,
    /// such as `0o100755`, for a tracked change that isn't conflicted; 0
    /// where the file is gone.
    pub modes: Option<FileModes>,
}

/// A tracked file's modes, from `git status` (`mI` and `mW`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileModes {
    pub index: u32,
    pub work_tree: u32,
}

impl FileModes {
    /// A regular file that isn't executable.
    pub const REGULAR: u32 = 0o100_644;
    /// A regular file that is.
    pub const EXECUTABLE: u32 = 0o100_755;
}

impl Change {
    /// Has changes in the index (and is not conflicted).
    #[must_use]
    pub fn is_staged(&self) -> bool {
        matches!(self.kind, ChangeKind::Tracked { index: Some(_), .. })
    }

    /// Has changes in the work tree that are not staged.
    #[must_use]
    pub fn is_unstaged(&self) -> bool {
        matches!(
            self.kind,
            ChangeKind::Tracked {
                work_tree: Some(_),
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Tracked {
        index: Option<EntryStatus>,
        work_tree: Option<EntryStatus>,
    },
    Untracked,
    Ignored,
    Conflicted(ConflictKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStatus {
    Modified,
    TypeChanged,
    Added,
    Deleted,
    Renamed,
    Copied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    BothModified,
    BothAdded,
    BothDeleted,
    AddedByUs,
    AddedByThem,
    DeletedByUs,
    DeletedByThem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub oid: Oid,
    pub is_head: bool,
    pub upstream: Option<Tracking>,
    /// Where pushes go when that isn't the upstream's remote: a fork
    /// pushed to through `branch.<name>.pushRemote` or
    /// `remote.pushDefault`, while pulls come from the upstream.
    pub push: Option<PushTarget>,
}

impl Branch {
    /// What the branch has to push, and what is new there: the push
    /// target's tracking when it pushes elsewhere, else the upstream's.
    /// `None` also when the push target has no copy of the branch yet.
    #[must_use]
    pub fn outgoing(&self) -> Option<&Tracking> {
        match &self.push {
            Some(push) => push.tracking.as_ref(),
            None => self.upstream.as_ref(),
        }
    }
}

/// A branch's push destination on a remote other than its upstream's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushTarget {
    /// The remote, as Git resolved it; may name no configured remote
    /// (`.` or a URL), which Bonsai doesn't push to.
    pub remote: String,
    /// The branch's name there: the local name, as `git push` uses.
    pub branch: String,
    /// How the branch and its copy there differ, for the current branch
    /// only; `None` before the first push.
    pub tracking: Option<Tracking>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracking {
    /// Short name such as `origin/main`.
    pub name: String,
    /// The upstream branch no longer exists on the remote.
    pub gone: bool,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteBranch {
    pub remote: String,
    pub name: String,
    pub oid: Oid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    /// The commit (or other object) the tag points at, peeled.
    pub target: Oid,
    pub annotated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub fetch_url: Option<String>,
    /// Only when a separate push URL is configured: the first one.
    pub push_url: Option<String>,
    /// How many push URLs past [`Remote::push_url`] it has; Git pushes
    /// to every one.
    pub more_push_urls: usize,
    /// The default branch this remote had before Bonsai saw it renamed,
    /// such as `master` (`remote.<name>.bonsaiRenamedFrom`).
    pub renamed_default_from: Option<String>,
}

impl Remote {
    /// Where pushes to this remote go: its push URL, else its URL.
    #[must_use]
    pub fn push_destination(&self) -> Option<&str> {
        self.push_url.as_deref().or(self.fetch_url.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// 0 for `stash@{0}`.
    pub index: usize,
    pub oid: Oid,
    pub message: String,
}

/// A multi-step Git operation waiting to be continued or aborted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InProgress {
    Merge,
    Rebase,
    /// `git am` applying patches.
    ApplyMailbox,
    CherryPick,
    Revert,
    Bisect,
}

/// A quick look at a repository, cheaper than a [`Snapshot`]: enough to
/// list it among recent repositories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Changed, added or untracked files (an untracked folder counts once).
    pub changes: usize,
    /// Commits ahead of and behind the upstream, when there is one.
    pub ahead_behind: Option<(u32, u32)>,
}

impl Repository {
    /// Reads a [`Summary`] with one `git status`, without listing every
    /// untracked file.
    ///
    /// # Errors
    /// When Git can't read the repository's status.
    pub fn summary(&self) -> Result<Summary> {
        let git = self.git();
        let output = git.run(
            &git.command([
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=normal",
                "--ignore-submodules=dirty",
            ])
            .cwd(self.root()),
        )?;
        let status = status::parse(&output.stdout)?;
        Ok(Summary {
            branch: status.head,
            changes: status
                .changes
                .iter()
                .filter(|c| c.kind != ChangeKind::Ignored)
                .count(),
            ahead_behind: status.ahead_behind,
        })
    }

    /// Fills in how the current branch and its copy on its push remote
    /// differ, when it pushes somewhere other than its upstream: no Git
    /// at all when the copy is at the branch or at the upstream.
    fn track_push(&self, refs: &mut refs::Refs) {
        let Some(branch) = refs.branches.iter_mut().find(|b| b.is_head) else {
            return;
        };
        let Some(push) = branch.push.as_mut() else {
            return;
        };
        let name = format!("{}/{}", push.remote, push.branch);
        // Joined, since remote names may contain `/`.
        let Some(copy) = refs
            .remote_branches
            .iter()
            .find(|r| format!("{}/{}", r.remote, r.name) == name)
        else {
            return;
        };
        let upstream_oid = branch.upstream.as_ref().and_then(|u| {
            refs.remote_branches
                .iter()
                .find(|r| format!("{}/{}", r.remote, r.name) == u.name)
                .map(|r| &r.oid)
        });
        let (ahead, behind) = if copy.oid == branch.oid {
            (0, 0)
        } else if upstream_oid == Some(&copy.oid)
            && let Some(upstream) = &branch.upstream
        {
            (upstream.ahead, upstream.behind)
        } else {
            let range = format!("refs/heads/{}...refs/remotes/{name}", branch.name);
            // The copy is there even when counting fails, so the counts
            // are only unknown, not "never pushed".
            let counts = self
                .git()
                .run(
                    &self
                        .git()
                        .command(["rev-list", "--left-right", "--count", range.as_str()])
                        .cwd(self.root()),
                )
                .map_or_default(|output| output.stdout_lossy());
            let mut counts = counts.split_whitespace().map(str::parse::<u32>);
            match (counts.next(), counts.next()) {
                (Some(Ok(ahead)), Some(Ok(behind))) => (ahead, behind),
                _ => (0, 0),
            }
        };
        push.tracking = Some(Tracking {
            name,
            gone: false,
            ahead,
            behind,
        });
    }

    /// Reads a [`Snapshot`]. Status, refs, remotes and stashes are read in
    /// parallel.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let git = self.git();
        let root = self.root();
        let (status, refs, remotes, stashes, worktrees, submodules, skipped) = thread::scope(
            |scope| {
                let status = (!self.is_bare()).then(|| {
                    scope.spawn(|| {
                        git.run(
                            &git.command([
                                "status",
                                "--porcelain=v2",
                                "-z",
                                "--branch",
                                // The refs say how far ahead and behind.
                                "--no-ahead-behind",
                                "--untracked-files=all",
                            ])
                            .cwd(root),
                        )
                    })
                });
                // The current branch's push counts need the refs, so they
                // are read here, alongside status.
                let refs = scope.spawn(|| -> Result<refs::Refs> {
                    let mut refs = self.refs_with_tracking()?;
                    self.track_push(&mut refs);
                    Ok(refs)
                });
                let remotes = scope.spawn(|| {
                    git.run_unchecked(
                        &git.command([
                            "config",
                            "-z",
                            "--get-regexp",
                            r"^(remote\..*\.(url|pushurl|bonsairenamedfrom)|remote\.pushdefault|branch\..*\.description|bonsai\.hide|alias\..*)$",
                        ])
                        .cwd(root),
                    )
                });
                let stashes = scope.spawn(|| {
                    git.run_unchecked(
                        &git.command(["stash", "list", "-z", "--format=%H%x1f%gs"])
                            .cwd(root),
                    )
                });
                let worktrees = scope.spawn(|| {
                    git.run_unchecked(&git.command(["worktree", "list", "--porcelain"]).cwd(root))
                });
                let submodules = scope.spawn(|| self.submodules());
                let skipped = scope.spawn(|| self.skipped_files());
                (
                    status.map(|h| h.join().expect("status thread")),
                    refs.join().expect("refs thread"),
                    remotes.join().expect("remotes thread"),
                    stashes.join().expect("stash thread"),
                    worktrees.join().expect("worktree thread"),
                    submodules.join().expect("submodule thread"),
                    skipped.join().expect("skipped thread"),
                )
            },
        );

        let mut refs = refs?;
        let remotes = remotes?;
        let remote_list = parse_remotes(&remotes.stdout);
        // A push remote that isn't a remote here (`.`, a URL, or a
        // pushDefault from global config naming a remote this repository
        // lacks) leaves pushes going to the upstream.
        for branch in &mut refs.branches {
            if branch
                .push
                .as_ref()
                .is_some_and(|p| !remote_list.iter().any(|r| r.name == p.remote))
            {
                branch.push = None;
            }
        }
        let mut edits = 0;
        let head = match status.transpose()? {
            Some(output) => {
                let status = status::parse(&output.stdout)?;
                edits = edit_stamp(root, &output.stdout, &status.changes);
                let head = match (status.head, status.oid) {
                    (Some(name), oid) => Head::Branch { name, oid },
                    (None, Some(oid)) => Head::Detached { oid },
                    (None, None) => return Err(Error::Parse("detached unborn HEAD".into())),
                };
                (head, status.changes)
            }
            None => (self.bare_head()?, Vec::new()),
        };

        let operation = self.in_progress();
        Ok(Snapshot {
            head: head.0,
            changes: head.1,
            edits,
            branches: refs.branches,
            remote_branches: refs.remote_branches,
            remote_heads: refs.remote_heads,
            tags: refs.tags,
            // `git config` exits 1 when nothing matches.
            remotes: remote_list,
            descriptions: parse_descriptions(&remotes.stdout),
            push_default: parse_push_default(&remotes.stdout),
            aliases: {
                // Git runs its own commands first, so those aliases never run.
                let commands = git_commands(git);
                let mut aliases = parse_aliases(&remotes.stdout);
                aliases.retain(|name, _| !commands.contains(name));
                aliases
            },
            hidden: parse_hidden(&remotes.stdout),
            stashes: parse_stashes(&stashes?.stdout_lossy()),
            // Bonsai's own place for testing commits isn't the person's.
            worktrees: crate::parse_worktrees(&worktrees?.stdout_lossy())
                .into_iter()
                .filter(|worktree| worktree.locked.as_deref() != Some(crate::TEST_WORKTREE_REASON))
                .collect(),
            // A submodule Git can't read shouldn't hide the repository.
            submodules: submodules.unwrap_or_default(),
            skipped: skipped.unwrap_or_default(),
            // Only operations that stop on conflicts: a bisect or `git am`
            // can carry a finished merge's leftover record.
            resolved_conflicts: if matches!(
                operation,
                Some(
                    InProgress::Merge
                        | InProgress::Rebase
                        | InProgress::CherryPick
                        | InProgress::Revert
                )
            ) {
                self.resolved_conflicts().unwrap_or_default()
            } else {
                Vec::new()
            },
            operation,
        })
    }

    fn bare_head(&self) -> Result<Head> {
        let git = self.git();
        let name = git
            .run_unchecked(
                &git.command(["symbolic-ref", "--short", "-q", "HEAD"])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        let oid = git.run_unchecked(
            &git.command(["rev-parse", "-q", "--verify", "HEAD"])
                .cwd(self.root()),
        )?;
        let oid = oid
            .status
            .success()
            .then(|| Oid::new(oid.stdout_lossy().trim()));
        let name = name.trim();
        Ok(match (name.is_empty(), oid) {
            (false, oid) => Head::Branch {
                name: name.to_owned(),
                oid,
            },
            (true, Some(oid)) => Head::Detached { oid },
            (true, None) => {
                return Err(Error::Parse("HEAD is neither a branch nor a commit".into()));
            }
        })
    }

    /// Detects an operation in progress from the state files Git leaves in
    /// the git dir.
    #[must_use]
    pub fn in_progress(&self) -> Option<InProgress> {
        let dir = self.git_dir();
        if dir.join("rebase-merge").is_dir() {
            Some(InProgress::Rebase)
        } else if dir.join("rebase-apply").is_dir() {
            Some(if dir.join("rebase-apply/applying").exists() {
                InProgress::ApplyMailbox
            } else {
                InProgress::Rebase
            })
        } else if dir.join("MERGE_HEAD").exists() {
            Some(InProgress::Merge)
        } else if dir.join("CHERRY_PICK_HEAD").exists() {
            Some(InProgress::CherryPick)
        } else if dir.join("REVERT_HEAD").exists() {
            Some(InProgress::Revert)
        } else if dir.join("BISECT_LOG").exists() {
            Some(InProgress::Bisect)
        } else {
            None
        }
    }
}

/// A number for what `changes` hold: status names each staged version, and
/// a file in the work tree is told by its size and when it was written.
fn edit_stamp(root: &std::path::Path, status: &[u8], changes: &[Change]) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut stamp = DefaultHasher::new();
    status.hash(&mut stamp);
    for change in changes {
        let on_disk = match change.kind {
            ChangeKind::Tracked { work_tree, .. } => work_tree.is_some(),
            ChangeKind::Untracked | ChangeKind::Conflicted(_) => true,
            ChangeKind::Ignored => false,
        };
        if on_disk && let Ok(metadata) = root.join(&change.path).symlink_metadata() {
            metadata.len().hash(&mut stamp);
            metadata.modified().ok().hash(&mut stamp);
        }
    }
    stamp.finish()
}

/// `git config -z --get-regexp` prints `key\nvalue\0` per entry.
/// The refs hidden from History, from `git config -z --get-regexp` output.
fn parse_hidden(bytes: &[u8]) -> Vec<String> {
    let mut hidden: Vec<String> = bytes
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('\n')?;
            (key == "bonsai.hide" && !value.trim().is_empty()).then(|| value.trim().to_owned())
        })
        .collect();
    hidden.sort();
    hidden.dedup();
    hidden
}

/// `remote.pushDefault` from `git config -z --get-regexp` output; the
/// last one wins, as it does for Git.
fn parse_push_default(bytes: &[u8]) -> Option<String> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('\n')?;
            (key == "remote.pushdefault").then(|| value.trim().to_owned())
        })
        .next_back()
        .filter(|value| !value.is_empty())
}

/// Git's own commands and the `git-*` programs it finds, read once: an
/// alias with one of their names never runs.
fn git_commands(git: &crate::Git) -> &'static std::collections::HashSet<String> {
    static COMMANDS: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    if let Some(commands) = COMMANDS.get() {
        return commands;
    }
    let commands: std::collections::HashSet<String> = git
        .run(&git.command(["--list-cmds=builtins,main,others"]))
        .map_or_default(|output| output.stdout_lossy().lines().map(str::to_owned).collect());
    if commands.is_empty() {
        // Ask again next time rather than keep a failure.
        static NONE: std::sync::OnceLock<std::collections::HashSet<String>> =
            std::sync::OnceLock::new();
        return NONE.get_or_init(std::collections::HashSet::new);
    }
    COMMANDS.get_or_init(|| commands)
}

/// Git aliases from `git config -z --get-regexp` output, leaving out names
/// Git itself wouldn't run (letters, digits and `-` only); a later one
/// wins, as it does for Git.
fn parse_aliases(bytes: &[u8]) -> BTreeMap<String, String> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('\n')?;
            let name = key.strip_prefix("alias.")?;
            let valid = !name.is_empty()
                && !name.starts_with('-')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            (valid && !value.trim().is_empty()).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Branch descriptions from `git config -z --get-regexp` output.
fn parse_descriptions(bytes: &[u8]) -> BTreeMap<String, String> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('\n')?;
            let name = key.strip_prefix("branch.")?.strip_suffix(".description")?;
            let value = value.trim();
            (!value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

fn parse_remotes(bytes: &[u8]) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    let mut renamed: Vec<(String, String)> = Vec::new();
    for entry in bytes.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = String::from_utf8_lossy(entry);
        let Some((key, value)) = entry.split_once('\n') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("remote.") else {
            continue;
        };
        let Some((name, field)) = rest.rsplit_once('.') else {
            continue;
        };
        if field == "bonsairenamedfrom" {
            // Applied after the loop, and only to a remote that is there.
            renamed.push((name.to_owned(), value.to_owned()));
            continue;
        }
        let index = remotes
            .iter()
            .position(|r| r.name == name)
            .unwrap_or_else(|| {
                remotes.push(Remote {
                    name: name.to_owned(),
                    fetch_url: None,
                    push_url: None,
                    more_push_urls: 0,
                    renamed_default_from: None,
                });
                remotes.len() - 1
            });
        let remote = &mut remotes[index];
        // The first URL is the one Git fetches from.
        match field {
            "url" if remote.fetch_url.is_none() => remote.fetch_url = Some(value.to_owned()),
            "pushurl" if value.is_empty() => {}
            "pushurl" if remote.push_url.is_none() => remote.push_url = Some(value.to_owned()),
            "pushurl" => remote.more_push_urls += 1,
            _ => {}
        }
    }
    for (name, from) in renamed {
        if let Some(remote) = remotes.iter_mut().find(|r| r.name == name) {
            remote.renamed_default_from = Some(from);
        }
    }
    remotes
}

fn parse_stashes(output: &str) -> Vec<Stash> {
    output
        .split('\0')
        .filter(|e| !e.trim().is_empty())
        .enumerate()
        .filter_map(|(index, entry)| {
            let (oid, message) = entry.trim_start_matches('\n').split_once('\u{1f}')?;
            Some(Stash {
                index,
                oid: Oid::new(oid),
                message: message.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_aliases_git_would_run() {
        let input = b"alias.st\nstatus -sb\0alias.lg\nlog --oneline\ngraph\0alias.bad.name\nx\0alias.st\nstatus\0alias.-x\ny\0remote.o.url\nu\0";
        let aliases = parse_aliases(input);
        assert_eq!(
            aliases.into_iter().collect::<Vec<_>>(),
            [
                ("lg".to_owned(), "log --oneline\ngraph".to_owned()),
                ("st".to_owned(), "status".to_owned()),
            ]
        );
    }

    #[test]
    fn parses_remotes_with_push_urls() {
        let input = b"remote.origin.url\nhttps://github.com/a/b.git\0\
remote.my.fork.url\ngit@github.com:me/b.git\0\
remote.origin.pushurl\nssh://push/b\0\
remote.origin.pushurl\nssh://mirror/b\0remote.my.fork.pushurl\n\0";
        let remotes = parse_remotes(input);
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[0].push_url.as_deref(), Some("ssh://push/b"));
        assert_eq!(remotes[0].more_push_urls, 1);
        assert_eq!(remotes[1].push_url, None);
        assert_eq!(remotes[1].name, "my.fork");
    }

    #[test]
    fn parses_stashes() {
        let stashes = parse_stashes("aa\u{1f}WIP on main: 1 one\0bb\u{1f}On main: tidy\0");
        assert_eq!(stashes.len(), 2);
        assert_eq!(stashes[1].index, 1);
        assert_eq!(stashes[1].message, "On main: tidy");
    }
}
