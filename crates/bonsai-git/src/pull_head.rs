//! A pull request's commits, kept in the local repository without a
//! branch: its head and the tip of its base branch live under
//! `refs/bonsai/pull/<number>/`, which no list of branches shows and the
//! history leaves out unless asked. With them here a file's diff can be
//! made locally, its commits open in History, and what changed since a
//! review can be compared.
//!
//! Nobody asked for these fetches, so they are bounded every way: a
//! fetch stops when it is cancelled, when the remote says nothing for
//! too long, when it has run too long or when it has brought too much;
//! and only the latest few pull requests' refs are kept.

use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{CancelToken, Error, Repository, Result, is_valid_ref_name};

/// Where pull requests' heads and bases are kept.
pub const PULL_REFS: &str = "refs/bonsai/pull/";

/// The file in the Git folder that lists the pull requests fetched, the
/// latest first: refs carry no time of their own once Git packs them.
pub const PULL_HEADS_FILE: &str = "bonsai-pull-heads";

/// The ref pull request `number`'s head is kept at.
#[must_use]
pub fn pull_head_ref(number: u64) -> String {
    format!("{PULL_REFS}{number}/head")
}

/// The ref the tip of pull request `number`'s base branch is kept at.
#[must_use]
pub fn pull_base_ref(number: u64) -> String {
    format!("{PULL_REFS}{number}/base")
}

/// A file's diff larger than this isn't made locally: nobody reads it,
/// and holding it costs memory.
pub const MOST_PULL_PATCH: usize = 8 * 1024 * 1024;

/// The refs of this many pull requests are kept, the latest fetched:
/// older ones are deleted after each fetch.
pub const MOST_PULL_HEADS: usize = 20;

/// A fetch that has received more than this is stopped: a pull request
/// isn't worth more to have here unasked.
pub const MOST_PULL_FETCH: u64 = 512 * 1024 * 1024;

/// A file's diff that takes longer than this to make is given up on.
const PATCH_TIME: Duration = Duration::from_secs(30);

/// What to fetch for a pull request, and from where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullFetch {
    pub number: u64,
    /// The remote the pull request is on (a remote's name).
    pub remote: String,
    /// Its base branch, on `remote`.
    pub base: String,
    /// Its head as a ref on `remote`, in full, such as
    /// `refs/pull/7/head` or `refs/heads/topic`: `None` when the head is
    /// only in a fork.
    pub head: Option<String>,
    /// Its head in a fork: a remote's name or a URL, and the branch
    /// there. Fetched when `head` is `None`.
    pub fork: Option<(String, String)>,
}

/// What bounds a pull request's fetch.
#[derive(Clone, Debug)]
pub struct PullLimits {
    /// Stops the fetch when cancelled.
    pub cancel: CancelToken,
    /// The fetch is stopped once the remote has said nothing for this
    /// long.
    pub stall: Duration,
    /// The fetch is stopped once it has run this long, whatever it says.
    pub total: Duration,
    /// The fetch is stopped once it has received more than this many
    /// bytes.
    pub most: u64,
}

impl PullLimits {
    /// Stopped by `cancel`, after `stall` of silence, after ten minutes,
    /// or past [`MOST_PULL_FETCH`].
    #[must_use]
    pub fn new(cancel: CancelToken, stall: Duration) -> Self {
        Self {
            cancel,
            stall,
            total: Duration::from_secs(600),
            most: MOST_PULL_FETCH,
        }
    }
}

/// Why a pull request's fetch was stopped before it was done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullStop {
    /// It was cancelled.
    Cancelled,
    /// The remote said nothing for the stall limit.
    Stalled,
    /// It ran for the whole time it may.
    TimedOut,
    /// It had received more than it may.
    TooLarge,
}

/// What a pull request's fetch brought.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullFetched {
    /// Whether the head was fetched just now.
    pub head: bool,
    /// Whether the tip of the base branch was fetched just now.
    pub base: bool,
    /// Why the fetch was stopped, when it was: what it hadn't fetched
    /// yet wasn't tried.
    pub stopped: Option<PullStop>,
    /// The pull requests whose refs were deleted afterwards, to keep
    /// only the latest [`MOST_PULL_HEADS`].
    pub pruned: Vec<u64>,
}

/// A file's diff in a pull request, made here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullPatch {
    /// Its hunks, as a host sends them (from the first `@@` on).
    Lines(String),
    /// There are no lines to show: a binary file, a rename alone, a
    /// change of mode.
    NoLines,
    /// It is more than [`MOST_PULL_PATCH`]: Git was stopped there.
    TooLarge,
}

/// The bytes a line of `git fetch --progress` says have been received,
/// as in `Receiving objects:  45% (450/1000), 5.12 MiB | 1.20 MiB/s`
/// (`Unpacking objects:` for a fetch of few objects).
fn received_bytes(line: &str) -> Option<u64> {
    // A small fetch is unpacked as it comes, and says so instead.
    let line = line.trim();
    let rest = line
        .strip_prefix("Receiving objects:")
        .or_else(|| line.strip_prefix("Unpacking objects:"))?;
    let (_, size) = rest.split_once("), ")?;
    let mut words = size.split_whitespace();
    let amount: f64 = words.next()?.parse().ok()?;
    let unit: u64 = match words.next()?.trim_end_matches(',') {
        "bytes" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return None,
    };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let bytes = (amount.max(0.0) * unit as f64) as u64;
    Some(bytes)
}

/// The pull request a hidden ref is of, when it is one of the two kept
/// for each: `refs/bonsai/pull/7/head` or `…/base`.
fn pull_of(name: &str) -> Option<u64> {
    let (number, which) = name.strip_prefix(PULL_REFS)?.split_once('/')?;
    if !matches!(which, "head" | "base") || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

impl Repository {
    /// Fetches a pull request's head and the tip of its base branch
    /// into [`pull_head_ref`] and [`pull_base_ref`]: no branch is made
    /// or moved, the remote's branches here included, nothing is checked
    /// out, no tag comes along, `FETCH_HEAD` is left alone, and Git
    /// starts no maintenance and writes no commit graph after it. What
    /// couldn't be fetched is left as it was: the answer says what came.
    ///
    /// The fetch is bounded by `limits`; once it is stopped, nothing
    /// more is asked of the remote. Afterwards the refs of all but the
    /// latest [`MOST_PULL_HEADS`] pull requests fetched are deleted, and
    /// those of `closed`, pull requests known to be closed or merged
    /// (never this one's).
    #[must_use]
    pub fn fetch_pull(
        &self,
        fetch: &PullFetch,
        limits: &PullLimits,
        closed: &[u64],
    ) -> PullFetched {
        let number = fetch.number;
        let mut fetched = PullFetched::default();
        let base = is_valid_ref_name(&fetch.base)
            .then(|| format!("+refs/heads/{}:{}", fetch.base, pull_base_ref(number)));
        let head = fetch
            .head
            .as_deref()
            .filter(|head| head.starts_with("refs/") && is_valid_ref_name(head))
            .map(|head| format!("+{head}:{}", pull_head_ref(number)));
        let both: Vec<String> = base.iter().chain(&head).cloned().collect();
        // Both at once; a ref the remote hasn't (a branch deleted after
        // its merge) fails the lot, so then each by itself.
        if !both.is_empty() {
            match self.fetch_hidden(&fetch.remote, &both, limits) {
                Ok(()) => {
                    fetched.base = base.is_some();
                    fetched.head = head.is_some();
                }
                Err(stop @ Some(_)) => fetched.stopped = stop,
                Err(None) if both.len() > 1 => {
                    for (refspec, came) in [(&base, &mut fetched.base), (&head, &mut fetched.head)]
                    {
                        let Some(refspec) = refspec else { continue };
                        if fetched.stopped.is_some() {
                            break;
                        }
                        match self.fetch_hidden(
                            &fetch.remote,
                            std::slice::from_ref(refspec),
                            limits,
                        ) {
                            Ok(()) => *came = true,
                            Err(stop) => fetched.stopped = stop,
                        }
                    }
                }
                Err(None) => {}
            }
        }
        if head.is_none()
            && fetched.stopped.is_none()
            && let Some((from, branch)) = &fetch.fork
            && is_valid_ref_name(branch)
        {
            let refspec = format!("+refs/heads/{branch}:{}", pull_head_ref(number));
            match self.fetch_hidden(from, &[refspec], limits) {
                Ok(()) => fetched.head = true,
                Err(stop) => fetched.stopped = stop,
            }
        }
        fetched.pruned = self.prune_pull_refs(number, closed);
        fetched
    }

    /// One fetch into hidden refs. `Err(Some(_))` when `limits` stopped
    /// it, `Err(None)` when Git failed by itself.
    fn fetch_hidden(
        &self,
        from: &str,
        refspecs: &[String],
        limits: &PullLimits,
    ) -> std::result::Result<(), Option<PullStop>> {
        if limits.cancel.is_cancelled() {
            return Err(Some(PullStop::Cancelled));
        }
        let mut args: Vec<OsString> = [
            // No commit graph is written for what came, whatever the
            // person's settings say of their own fetches.
            "-c",
            "fetch.writeCommitGraph=false",
            "fetch",
            // Each line of progress says the remote is still there, and
            // how much has come.
            "--progress",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--no-prune",
            // No `gc --auto` or `maintenance run --auto` afterwards:
            // that is for fetches the person makes.
            "--no-auto-maintenance",
            // Only the refs named here are written: without this Git
            // also moves the remote's branch here (`origin/main`) to
            // what it just saw.
            "--refmap=",
            "--",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.push(from.into());
        args.extend(refspecs.iter().map(Into::into));

        // Stops this fetch when it stalls, brings too much, or is
        // cancelled.
        let started = Instant::now();
        let own = CancelToken::new();
        let done = AtomicBool::new(false);
        let stalled = AtomicBool::new(false);
        let too_large = Arc::new(AtomicBool::new(false));
        // Milliseconds since `started` of the last thing Git said.
        let last = Arc::new(AtomicU64::new(0));
        let command = self
            .git()
            .command(args)
            .cwd(self.root())
            .cancel(own.clone())
            .timeout(limits.total)
            .on_stderr({
                let (last, too_large, own, most) =
                    (last.clone(), too_large.clone(), own.clone(), limits.most);
                move |line| {
                    let now = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    last.store(now, Ordering::Relaxed);
                    if received_bytes(line).is_some_and(|bytes| bytes > most) {
                        too_large.store(true, Ordering::Relaxed);
                        own.cancel();
                    }
                }
            });
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let quiet = started
                        .elapsed()
                        .saturating_sub(Duration::from_millis(last.load(Ordering::Relaxed)));
                    if limits.cancel.is_cancelled() {
                        own.cancel();
                        return;
                    }
                    if quiet >= limits.stall {
                        stalled.store(true, Ordering::Relaxed);
                        own.cancel();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            let result = self.git().run(&command);
            done.store(true, Ordering::Relaxed);
            result
        });
        match result {
            Ok(_) => Ok(()),
            Err(Error::TimedOut(_)) => Err(Some(PullStop::TimedOut)),
            Err(Error::Cancelled) if too_large.load(Ordering::Relaxed) => {
                Err(Some(PullStop::TooLarge))
            }
            Err(Error::Cancelled) if stalled.load(Ordering::Relaxed) => {
                Err(Some(PullStop::Stalled))
            }
            Err(Error::Cancelled) => Err(Some(PullStop::Cancelled)),
            Err(_) => Err(None),
        }
    }

    /// The pull requests that have hidden refs here, each with its
    /// refs' names.
    #[must_use]
    pub fn pull_refs(&self) -> Vec<(u64, Vec<String>)> {
        let Ok(output) = self.git().run(
            &self
                .git()
                .command(["for-each-ref", "--format=%(refname)", PULL_REFS])
                .cwd(self.root()),
        ) else {
            return Vec::new();
        };
        let mut pulls: Vec<(u64, Vec<String>)> = Vec::new();
        for name in output.stdout_lossy().lines() {
            // Anything else under there isn't Bonsai's to delete.
            let Some(number) = pull_of(name) else {
                continue;
            };
            match pulls.iter_mut().find(|(of, _)| *of == number) {
                Some((_, names)) => names.push(name.to_owned()),
                None => pulls.push((number, vec![name.to_owned()])),
            }
        }
        pulls
    }

    /// Notes that pull request `fetched` was just fetched, then deletes
    /// the hidden refs of every pull request but the latest
    /// [`MOST_PULL_HEADS`] fetched, and of those in `closed` (never
    /// `fetched`'s own). Only refs under [`PULL_REFS`] that are a pull
    /// request's head or base are deleted, one `update-ref -d` each;
    /// their commits go with Git's next clean-up, when nothing else
    /// holds them. Returns the pull requests whose refs went.
    #[must_use]
    pub fn prune_pull_refs(&self, fetched: u64, closed: &[u64]) -> Vec<u64> {
        let pulls = self.pull_refs();
        let file = self.common_dir().join(PULL_HEADS_FILE);
        // The latest first. One with refs that the list doesn't name
        // (the list was lost) is older than any it names.
        let mut order: Vec<u64> = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .filter(|number| *number != fetched)
            .collect();
        order.insert(0, fetched);
        order.dedup();
        let mut unlisted: Vec<u64> = pulls
            .iter()
            .map(|(number, _)| *number)
            .filter(|number| !order.contains(number))
            .collect();
        unlisted.sort_unstable_by(|a, b| b.cmp(a));
        order.extend(unlisted);
        // Only pull requests that have refs count towards the most.
        order.retain(|number| *number == fetched || pulls.iter().any(|(of, _)| of == number));
        let mut seen = std::collections::HashSet::new();
        order.retain(|number| seen.insert(*number));
        let mut pruned = Vec::new();
        let mut kept = Vec::new();
        for (rank, number) in order.into_iter().enumerate() {
            let goes = number != fetched && (rank >= MOST_PULL_HEADS || closed.contains(&number));
            if !goes {
                kept.push(number);
                continue;
            }
            let Some((_, names)) = pulls.iter().find(|(of, _)| *of == number) else {
                continue;
            };
            let mut gone = true;
            for name in names {
                gone &= self
                    .git()
                    .run(
                        &self
                            .git()
                            .command(["update-ref", "-d", name.as_str()])
                            .cwd(self.root()),
                    )
                    .is_ok();
            }
            if gone {
                pruned.push(number);
            } else {
                kept.push(number);
            }
        }
        let list = kept
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let _ = std::fs::write(&file, list);
        pruned
    }

    /// Whether a branch, remote branch or tag reaches commit `sha`: one
    /// that none reaches doesn't show in the history unless it is asked
    /// to walk from somewhere else too.
    #[must_use]
    pub fn is_on_a_branch_or_tag(&self, sha: &str) -> bool {
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command([
                        "for-each-ref",
                        "--count=1",
                        "--format=%(refname)",
                        "--contains",
                        sha,
                        "refs/heads/",
                        "refs/remotes/",
                        "refs/tags/",
                    ])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success() && !output.stdout_lossy().trim().is_empty())
    }

    /// The commit a pull request's diffs are made from: where `head`
    /// left `base`, as in `git diff base...head`. Found once for all of
    /// a pull request's files.
    ///
    /// # Errors
    /// When either commit isn't here, or they share no history.
    pub fn pull_merge_base(&self, base: &str, head: &str) -> Result<String> {
        let output = self.git().run(
            &self
                .git()
                .command(["merge-base", "--end-of-options", base, head])
                .timeout(PATCH_TIME)
                .cwd(self.root()),
        )?;
        let found = output.stdout_lossy().trim().to_owned();
        if found.is_empty() {
            return Err(Error::Parse("merge-base named no commit".into()));
        }
        Ok(found)
    }

    /// `path`'s diff in a pull request: what `head` changed since
    /// `from`, the commit it left its base at
    /// ([`Self::pull_merge_base`]). `old_path` is the file's name before
    /// a rename.
    ///
    /// Git is stopped when `cancel` is cancelled, after
    /// [`MOST_PULL_PATCH`] of output (never held in memory past that),
    /// and after half a minute; and it fetches nothing: in a partial
    /// clone, a file whose contents aren't here has no diff made.
    ///
    /// # Errors
    /// When Git can't make the diff, such as for commits that aren't
    /// here, or was stopped.
    pub fn pull_file_patch(
        &self,
        from: &str,
        head: &str,
        path: &str,
        old_path: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<PullPatch> {
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            "--unified=3",
            "--end-of-options",
            from,
            head,
            "--",
            path,
        ];
        args.extend(old_path);
        let output = self.git().run(
            &self
                .git()
                .command(args)
                // The paths are the host's words: taken as they are, not
                // as patterns.
                .env("GIT_LITERAL_PATHSPECS", "1")
                // Contents a partial clone left out stay out: reading a
                // diff asks the remote for nothing.
                .env("GIT_NO_LAZY_FETCH", "1")
                .cancel(cancel.clone())
                .timeout(PATCH_TIME)
                .stdout_limit(MOST_PULL_PATCH)
                .cwd(self.root()),
        );
        let output = match output {
            Ok(output) => output,
            Err(Error::TooMuchOutput(_)) => return Ok(PullPatch::TooLarge),
            Err(error) => return Err(error),
        };
        let diff = output.stdout_lossy();
        let hunks = if diff.starts_with("@@ ") {
            Some(0)
        } else {
            diff.find("\n@@ ").map(|at| at + 1)
        };
        Ok(hunks.map_or(PullPatch::NoLines, |at| {
            PullPatch::Lines(diff[at..].trim_end_matches('\n').to_owned())
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{pull_of, received_bytes};

    #[test]
    fn reads_how_much_a_fetch_has_received() {
        let line = "Receiving objects:  45% (450/1000), 5.12 MiB | 1.20 MiB/s";
        assert_eq!(received_bytes(line), Some(5_368_709));
        assert_eq!(
            received_bytes("Receiving objects: 100% (3/3), 276 bytes | 276.00 KiB/s, done."),
            Some(276)
        );
        assert_eq!(
            received_bytes("Receiving objects:   1% (1/100), 1.50 GiB | 9.00 MiB/s"),
            Some(1_610_612_736)
        );
        // No size yet, and lines that aren't of objects received.
        assert_eq!(
            received_bytes("Unpacking objects: 100% (5/5), 1.00 MiB | 4.33 MiB/s, done."),
            Some(1 << 20)
        );
        assert_eq!(received_bytes("Receiving objects:   0% (1/1000)"), None);
        assert_eq!(received_bytes("Resolving deltas: 100% (3/3), done."), None);
        assert_eq!(received_bytes("remote: Counting objects: 5, done."), None);
    }

    #[test]
    fn only_a_pull_requests_head_and_base_are_its_hidden_refs() {
        assert_eq!(pull_of("refs/bonsai/pull/7/head"), Some(7));
        assert_eq!(pull_of("refs/bonsai/pull/7/base"), Some(7));
        assert_eq!(pull_of("refs/bonsai/pull/7/other"), None);
        assert_eq!(pull_of("refs/bonsai/pull/x/head"), None);
        assert_eq!(pull_of("refs/bonsai/pull/7/head/more"), None);
        assert_eq!(pull_of("refs/bonsai/history/main/1"), None);
        assert_eq!(pull_of("refs/heads/bonsai/pull/7/head"), None);
    }
}
