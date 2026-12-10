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
/// open a window or the terminal to ask for a password. What's saved
/// still answers.
#[must_use]
pub fn unattended(git: &Git) -> Git {
    let git = git
        .clone()
        .with_env("GCM_INTERACTIVE", "never")
        .with_env("SSH_ASKPASS_REQUIRE", "never")
        .with_env("GIT_TERMINAL_PROMPT", "0")
        .with_env("GH_PROMPT_DISABLED", "1");
    // Added after any Git config the environment already sets this way.
    let count = git
        .env_var("GIT_CONFIG_COUNT")
        .and_then(|count| count.trim().parse::<usize>().ok())
        .unwrap_or(0);
    git.with_env("GIT_CONFIG_COUNT", (count + 1).to_string())
        .with_env(format!("GIT_CONFIG_KEY_{count}"), "credential.interactive")
        .with_env(format!("GIT_CONFIG_VALUE_{count}"), "never")
}

/// `git` for this repository, with SSH told never to ask on the terminal
/// (a host key or passphrase) unless the person chose their own SSH
/// command, which would win over this.
fn batch_ssh(git: &Git, root: &Path) -> Git {
    let own = ["GIT_SSH_COMMAND", "GIT_SSH"]
        .iter()
        .any(|key| git.env_var(key).is_some())
        || git
            .run_unchecked(&git.command(["config", "core.sshCommand"]).cwd(root))
            .is_ok_and(|output| !output.stdout_lossy().trim().is_empty());
    if own {
        git.clone()
    } else {
        git.clone()
            .with_env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
    }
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
    let claims: Vec<Claim> = paths
        .iter()
        .map(|path| {
            if !path.exists() {
                return Claim::Skip;
            }
            let repository = match Repository::open(git, path) {
                Ok(repository) => repository,
                Err(error) => return Claim::Broken(reason(&error.to_string())),
            };
            let common = repository.common_dir();
            let common = std::fs::canonicalize(&common).unwrap_or(common);
            if !seen.lock().is_ok_and(|mut seen| seen.insert(common)) {
                return Claim::Skip;
            }
            let git = batch_ssh(git, repository.root());
            match Repository::open(&git, path) {
                Ok(repository) => Claim::Fetch(repository),
                Err(error) => Claim::Broken(reason(&error.to_string())),
            }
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
                    let Some(claim) = claims.get(index) else {
                        return;
                    };
                    let outcome = if cancel.is_cancelled() {
                        FetchOutcome::Skipped
                    } else {
                        match claim {
                            Claim::Fetch(repository) => fetch_one(repository, stall, cancel),
                            Claim::Broken(reason) => FetchOutcome::Failed(reason.clone()),
                            Claim::Skip => FetchOutcome::Skipped,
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

/// What to do with one path, decided in order before any fetch starts.
enum Claim {
    Fetch(Repository),
    /// Gone, or its Git folder is fetched with another.
    Skip,
    /// There, but Git won't open it: why.
    Broken(String),
}

fn fetch_one(repository: &Repository, stall: Duration, cancel: &CancelToken) -> FetchOutcome {
    // Each remote on its own: Git shows no progress for `--all`, and the
    // limit is on silence, not on how long a big fetch takes.
    let (bundles, others) = repository.fetch_all_remotes_split();
    let remotes: Vec<String> = others.into_iter().chain(bundles).collect();
    if remotes.is_empty() {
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
    let heard = move || {
        let now = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        last.store(now, Ordering::Relaxed);
    };
    let progress: bonsai_git::Progress = Arc::new({
        let heard = heard.clone();
        move |_| heard()
    });
    let result = remotes.iter().try_for_each(|remote| {
        heard();
        repository.fetch(
            Some(remote),
            true,
            Some(progress.clone()),
            Some(own.clone()),
        )
    });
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
        (0, 0) => "Nothing else to fetch".to_owned(),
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
            1 => "The open tab fetches on its own.".to_owned(),
            _ => "Open tabs fetch on their own.".to_owned(),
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

    #[test]
    fn adds_to_config_the_environment_already_sets() {
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_COUNT", "2")
            .with_env("GIT_CONFIG_KEY_0", "a.b")
            .with_env("GIT_CONFIG_VALUE_0", "1")
            .with_env("GIT_CONFIG_KEY_1", "c.d")
            .with_env("GIT_CONFIG_VALUE_1", "2");
        let git = unattended(&git);
        assert_eq!(git.env_var("GIT_CONFIG_COUNT").as_deref(), Some("3"));
        assert_eq!(
            git.env_var("GIT_CONFIG_KEY_2").as_deref(),
            Some("credential.interactive")
        );
        assert_eq!(git.env_var("GIT_CONFIG_KEY_0").as_deref(), Some("a.b"));
    }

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
            description.ends_with("Open tabs fetch on their own."),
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
        assert_eq!(summary(&results, 0).0, "Nothing else to fetch");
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
