//! Fetch All Repositories: every pinned and recent repository that isn't
//! open in a tab, a few at a time in the background, without asking for
//! passwords. Open tabs fetch through their own queue, so their views
//! follow.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bonsai_git::{CancelToken, Git, Repository};

/// At most this many fetch at once.
const AT_ONCE: usize = 3;

/// A fetch with no progress for this long is stopped: a remote that
/// doesn't answer shouldn't hold up the rest.
pub const STALL_LIMIT: Duration = Duration::from_secs(60);

/// At most this many failures are listed in the notice.
const LISTED: usize = 3;

/// How one repository's fetch went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchOutcome {
    Fetched,
    /// It has no remotes to fetch from.
    NoRemote,
    /// Its folder is gone, or it shares its Git folder with one already
    /// fetched (a worktree, or an open tab): nothing to say about it.
    Skipped,
    /// Why, in Git's words, first line.
    Failed(String),
}

/// Git for fetches nobody is watching: a credential helper or SSH may not
/// open a window to ask for a password. What's saved still answers.
#[must_use]
pub fn unattended(git: &Git) -> Git {
    let mut git = git
        .clone()
        .with_env("GCM_INTERACTIVE", "never")
        .with_env("SSH_ASKPASS_REQUIRE", "never")
        .with_env("GH_PROMPT_DISABLED", "1");
    // Only when the person's own environment sets no Git config this way.
    if std::env::var_os("GIT_CONFIG_COUNT").is_none() {
        git = git
            .with_env("GIT_CONFIG_COUNT", "1")
            .with_env("GIT_CONFIG_KEY_0", "credential.interactive")
            .with_env("GIT_CONFIG_VALUE_0", "never");
    }
    git
}

/// Fetches every remote of each repository at `paths`, [`AT_ONCE`] at a
/// time, each stopped once it makes no progress for `stall` or when
/// `cancel` is cancelled. Repositories sharing a Git folder with one in
/// `fetched` (canonical common dirs, such as open tabs') or with an earlier
/// path are skipped. Results are in the order given.
pub fn fetch_repositories(
    git: &Git,
    paths: &[PathBuf],
    fetched: HashSet<PathBuf>,
    stall: Duration,
    cancel: &CancelToken,
) -> Vec<(PathBuf, FetchOutcome)> {
    let seen = Mutex::new(fetched);
    // Claim each repository's Git folder in order, so of two worktrees
    // the first listed is fetched.
    let claims: Vec<Option<Repository>> = paths
        .iter()
        .map(|path| {
            let repository = Repository::open(git, path).ok()?;
            let common = repository.common_dir();
            let common = std::fs::canonicalize(&common).unwrap_or(common);
            seen.lock().ok()?.insert(common).then_some(repository)
        })
        .collect();
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<FetchOutcome>>> =
        paths.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(paths.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = paths.get(index) else {
                        return;
                    };
                    let outcome = if cancel.is_cancelled() {
                        FetchOutcome::Skipped
                    } else {
                        match &claims[index] {
                            Some(repository) => fetch_one(repository, stall, cancel),
                            None if path.exists() && !is_repository(git, path) => {
                                FetchOutcome::Failed(
                                    "This folder isn't a Git repository any more.".to_owned(),
                                )
                            }
                            None => FetchOutcome::Skipped,
                        }
                    };
                    if let Ok(mut slot) = results[index].lock() {
                        *slot = Some(outcome);
                    }
                }
            });
        }
    });
    paths
        .iter()
        .zip(results)
        .map(|(path, slot)| {
            let outcome = slot
                .into_inner()
                .ok()
                .flatten()
                .unwrap_or(FetchOutcome::Skipped);
            (path.clone(), outcome)
        })
        .collect()
}

fn is_repository(git: &Git, path: &Path) -> bool {
    Repository::open(git, path).is_ok()
}

fn fetch_one(repository: &Repository, stall: Duration, cancel: &CancelToken) -> FetchOutcome {
    let git = repository.git();
    let remotes = git
        .run(&git.command(["remote"]).cwd(repository.root()))
        .map_or_default(|output| output.stdout_lossy());
    if remotes.trim().is_empty() {
        return FetchOutcome::NoRemote;
    }
    // Stops this fetch when it stalls, or when all are cancelled.
    let started = Instant::now();
    let own = CancelToken::new();
    let done = Arc::new(AtomicBool::new(false));
    let stalled = Arc::new(AtomicBool::new(false));
    // Milliseconds since `started` of the last progress Git reported.
    let last = Arc::new(AtomicU64::new(0));
    let watchdog = {
        let (own, done, stalled, last, cancel) = (
            own.clone(),
            done.clone(),
            stalled.clone(),
            last.clone(),
            cancel.clone(),
        );
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let quiet = started
                    .elapsed()
                    .saturating_sub(Duration::from_millis(last.load(Ordering::Relaxed)));
                if cancel.is_cancelled() {
                    own.cancel();
                    return;
                }
                if quiet >= stall {
                    stalled.store(true, Ordering::Relaxed);
                    own.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let progress: bonsai_git::Progress = Arc::new(move |_| {
        let now = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        last.store(now, Ordering::Relaxed);
    });
    let result = repository.fetch(None, true, Some(progress), Some(own));
    done.store(true, Ordering::Relaxed);
    let _ = watchdog.join();
    match result {
        Ok(()) => FetchOutcome::Fetched,
        Err(bonsai_git::Error::Cancelled) if stalled.load(Ordering::Relaxed) => {
            FetchOutcome::Failed(format!(
                "Stopped after {} seconds without an answer.",
                stall.as_secs().max(1)
            ))
        }
        Err(bonsai_git::Error::Cancelled) => FetchOutcome::Skipped,
        Err(error) => FetchOutcome::Failed(reason(&error.to_string())),
    }
}

/// The first line of Git's message, without its `fatal:` label.
fn reason(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line = line
        .strip_prefix("fatal: ")
        .or_else(|| line.strip_prefix("error: "))
        .unwrap_or(line);
    let mut chars = line.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The notice's title and description for these results, and how many
/// open tabs fetch separately. Whether anything failed, too.
#[must_use]
pub fn summary(results: &[(PathBuf, FetchOutcome)], open: usize) -> (String, Option<String>, bool) {
    let fetched = results
        .iter()
        .filter(|(_, outcome)| *outcome == FetchOutcome::Fetched)
        .count();
    let failed: Vec<String> = results
        .iter()
        .filter_map(|(path, outcome)| match outcome {
            FetchOutcome::Failed(reason) => Some(format!(
                "{}: {reason}",
                path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned()
                )
            )),
            _ => None,
        })
        .collect();
    let title = match (fetched, failed.len()) {
        (0, 0) if open == 0 => "No other repositories to fetch".to_owned(),
        (0, 0) => "Fetching the open tabs".to_owned(),
        (1, 0) => "Fetched 1 repository".to_owned(),
        (n, 0) => format!("Fetched {n} repositories"),
        (n, f) => format!("Fetched {n} of {} repositories", n + f),
    };
    let mut lines: Vec<String> = failed.iter().take(LISTED).cloned().collect();
    if failed.len() > LISTED {
        lines.push(format!("And {} more.", failed.len() - LISTED));
    }
    if open > 0 {
        lines.push(match open {
            1 => "1 open tab is fetching separately.".to_owned(),
            n => format!("{n} open tabs are fetching separately."),
        });
    }
    (
        title,
        (!lines.is_empty()).then(|| lines.join("\n")),
        !failed.is_empty(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let git = Git::locate(None).unwrap();
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(cwd))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    }

    #[test]
    fn fetches_each_and_says_which_couldnt() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let origin = base.join("origin.git");
        git(base, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        // Someone else pushes to origin after the clone.
        let other = base.join("other");
        git(
            base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        std::fs::write(other.join("a.txt"), "a\n").unwrap();
        git(&other, &["add", "."]);
        git(&other, &["commit", "-qm", "Start"]);
        git(&other, &["push", "-q", "origin", "main"]);
        let mine = base.join("mine");
        git(
            base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                mine.to_str().unwrap(),
            ],
        );
        std::fs::write(other.join("b.txt"), "b\n").unwrap();
        git(&other, &["add", "."]);
        git(&other, &["commit", "-qm", "More"]);
        git(&other, &["push", "-q", "origin", "main"]);
        let pushed = git(&other, &["rev-parse", "HEAD"]);

        let alone = base.join("alone");
        git(base, &["init", "-q", alone.to_str().unwrap()]);
        let broken = base.join("broken");
        git(base, &["init", "-q", broken.to_str().unwrap()]);
        git(
            &broken,
            &[
                "remote",
                "add",
                "origin",
                base.join("gone.git").to_str().unwrap(),
            ],
        );

        let paths = vec![mine.clone(), alone.clone(), broken.clone()];
        let results = fetch_repositories(
            &Git::locate(None).unwrap(),
            &paths,
            HashSet::new(),
            STALL_LIMIT,
            &CancelToken::new(),
        );
        assert_eq!(results.len(), 3);
        assert_eq!(results[0], (mine.clone(), FetchOutcome::Fetched));
        assert_eq!(results[1], (alone, FetchOutcome::NoRemote));
        assert!(matches!(&results[2], (path, FetchOutcome::Failed(_)) if *path == broken));
        assert_eq!(git(&mine, &["rev-parse", "origin/main"]), pushed);

        let (title, description, failed) = summary(&results, 2);
        assert_eq!(title, "Fetched 1 of 2 repositories");
        assert!(failed);
        let description = description.unwrap();
        assert!(description.starts_with("broken: "), "{description}");
        assert!(!description.contains("fatal:"), "{description}");
        assert!(
            description.ends_with("2 open tabs are fetching separately."),
            "{description}"
        );

        // A worktree of a repository already fetched, or open in a tab, is
        // skipped; so is a folder that's gone.
        let linked = base.join("linked");
        git(
            &mine,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        let open = std::fs::canonicalize(mine.join(".git")).unwrap();
        let results = fetch_repositories(
            &Git::locate(None).unwrap(),
            &[linked.clone(), base.join("gone")],
            HashSet::from([open]),
            STALL_LIMIT,
            &CancelToken::new(),
        );
        assert_eq!(
            results,
            vec![
                (linked, FetchOutcome::Skipped),
                (base.join("gone"), FetchOutcome::Skipped),
            ]
        );
        assert_eq!(summary(&results, 0).0, "No other repositories to fetch");
    }

    #[test]
    fn stops_one_that_takes_too_long() {
        let dir = tempfile::tempdir().unwrap();
        let slow = dir.path().join("slow");
        git(dir.path(), &["init", "-q", slow.to_str().unwrap()]);
        // A remote whose transport never answers.
        git(&slow, &["remote", "add", "origin", "ext::sleep 30"]);
        git(&slow, &["config", "protocol.ext.allow", "always"]);
        let started = Instant::now();
        let results = fetch_repositories(
            &Git::locate(None).unwrap(),
            &[slow],
            HashSet::new(),
            Duration::from_millis(500),
            &CancelToken::new(),
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            matches!(&results[0].1, FetchOutcome::Failed(reason) if reason.starts_with("Stopped after")),
            "{results:?}"
        );
    }
}
