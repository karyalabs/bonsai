//! Fetch All Repositories: every pinned and recent repository that isn't
//! open in a tab, a few at a time in the background. Open tabs fetch
//! through their own queue, so their views follow.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bonsai_git::{CancelToken, Git, Repository};

/// At most this many fetch at once: each may ask for a password.
const AT_ONCE: usize = 3;

/// A fetch that takes longer is stopped: a remote that doesn't answer
/// shouldn't hold up the rest.
pub const TIME_LIMIT: Duration = Duration::from_secs(120);

/// How one repository's fetch went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchOutcome {
    Fetched,
    /// It has no remotes to fetch from.
    NoRemote,
    /// Git's reason, first line.
    Failed(String),
}

/// Fetches every remote of each repository at `paths`, [`AT_ONCE`] at a
/// time, each stopped after `limit` or when `cancel` is cancelled.
/// Results are in the order given.
pub fn fetch_repositories(
    git: &Git,
    paths: &[PathBuf],
    limit: Duration,
    cancel: &CancelToken,
) -> Vec<(PathBuf, FetchOutcome)> {
    let mut results = Vec::with_capacity(paths.len());
    for chunk in paths.chunks(AT_ONCE) {
        if cancel.is_cancelled() {
            break;
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|path| {
                    scope.spawn(move || (path.clone(), fetch_one(git, path, limit, cancel)))
                })
                .collect();
            for handle in handles {
                if let Ok(result) = handle.join() {
                    results.push(result);
                }
            }
        });
    }
    results
}

fn fetch_one(git: &Git, path: &Path, limit: Duration, cancel: &CancelToken) -> FetchOutcome {
    let repository = match Repository::open(git, path) {
        Ok(repository) => repository,
        Err(error) => return FetchOutcome::Failed(first_line(&error.to_string())),
    };
    let remotes = git
        .run(&git.command(["remote"]).cwd(repository.root()))
        .map_or_default(|output| output.stdout_lossy());
    if remotes.trim().is_empty() {
        return FetchOutcome::NoRemote;
    }
    // Stops this fetch at the time limit, or when all are cancelled.
    let own = CancelToken::new();
    let done = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let (own, done, cancel) = (own.clone(), done.clone(), cancel.clone());
        std::thread::spawn(move || {
            let started = Instant::now();
            while !done.load(Ordering::Relaxed) {
                if cancel.is_cancelled() || started.elapsed() >= limit {
                    own.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let result = repository.fetch(None, true, None, Some(own.clone()));
    done.store(true, Ordering::Relaxed);
    let _ = watchdog.join();
    match result {
        Ok(()) => FetchOutcome::Fetched,
        Err(bonsai_git::Error::Cancelled) if !cancel.is_cancelled() => {
            FetchOutcome::Failed(format!(
                "Stopped after {} seconds without an answer.",
                limit.as_secs()
            ))
        }
        Err(error) => FetchOutcome::Failed(first_line(&error.to_string())),
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The notice's title and description for these results, and how many
/// open tabs fetch on their own.
#[must_use]
pub fn summary(results: &[(PathBuf, FetchOutcome)], open: usize) -> (String, Option<String>) {
    let fetched = results
        .iter()
        .filter(|(_, outcome)| *outcome == FetchOutcome::Fetched)
        .count()
        + open;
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
        (0, 0) => "No repositories to fetch".to_owned(),
        (1, 0) => "Fetched 1 repository".to_owned(),
        (n, 0) => format!("Fetched {n} repositories"),
        (n, f) => format!("Fetched {n} of {} repositories", n + f),
    };
    let mut lines = failed;
    if open > 0 {
        lines.push(match open {
            1 => "The open tab fetches on its own and shows its result there.".to_owned(),
            n => format!("The {n} open tabs fetch on their own and show their results there."),
        });
    }
    (title, (!lines.is_empty()).then(|| lines.join("\n")))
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
            TIME_LIMIT,
            &CancelToken::new(),
        );
        assert_eq!(results.len(), 3);
        assert_eq!(results[0], (mine.clone(), FetchOutcome::Fetched));
        assert_eq!(results[1], (alone, FetchOutcome::NoRemote));
        assert!(matches!(&results[2], (path, FetchOutcome::Failed(_)) if *path == broken));
        assert_eq!(git(&mine, &["rev-parse", "origin/main"]), pushed);

        let (title, description) = summary(&results, 2);
        assert_eq!(title, "Fetched 3 of 4 repositories");
        let description = description.unwrap();
        assert!(description.starts_with("broken: "), "{description}");
        assert!(description.contains("The 2 open tabs"), "{description}");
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
