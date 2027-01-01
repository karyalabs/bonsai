//! Refreshes a repository when its files change (`FSEvents` on macOS).

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use bonsai_git::Repository;
use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::{Context, Task};
use notify::{RecursiveMode, Watcher as _};

use super::RepositoryModel;

pub(super) struct Watcher {
    _watcher: notify::RecommendedWatcher,
    _task: Task<()>,
}

impl Watcher {
    /// Starts watching; `None` when the platform watcher cannot start, in
    /// which case the app still refreshes after its own operations.
    pub(super) fn start(
        repository: &Repository,
        debounce: Duration,
        cx: &mut Context<RepositoryModel>,
    ) -> Option<Self> {
        let (sender, mut receiver) = mpsc::unbounded::<Vec<PathBuf>>();
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        // A linked worktree's branches, remotes and config are in the
        // repository it belongs to, which also holds its own git dir.
        let common = real(&repository.common_dir());
        let places = Places {
            root: real(repository.root()),
            git_dir: common.clone(),
        };
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // Linux also reports reads, which a refresh is full of.
                if let Ok(event) = event
                    && !event.kind.is_access()
                    && event.paths.iter().any(|path| places.is_relevant(path))
                {
                    // Work tree files that changed, for local history.
                    let work_tree: Vec<PathBuf> = event
                        .paths
                        .iter()
                        .filter(|path| !places.in_git_dir(path))
                        .cloned()
                        .collect();
                    let _ = sender.unbounded_send(work_tree);
                }
            })
            .ok()?;
        watcher
            .watch(repository.root(), RecursiveMode::Recursive)
            .ok()?;
        let git_dir = real(repository.git_dir());
        if !git_dir.starts_with(real(repository.root())) {
            // A linked worktree's, or a submodule's.
            watcher.watch(&git_dir, RecursiveMode::Recursive).ok()?;
        }
        if common != git_dir {
            // Not all of it: a bare repository can hold its worktrees, and
            // what is built in the others is nothing to this one.
            watcher.watch(&common, RecursiveMode::NonRecursive).ok()?;
            for (dir, mode) in [
                ("refs", RecursiveMode::Recursive),
                ("reftable", RecursiveMode::Recursive),
                ("worktrees", RecursiveMode::NonRecursive),
            ] {
                let dir = common.join(dir);
                if dir.is_dir() {
                    watcher.watch(&dir, mode).ok()?;
                }
            }
        }

        let task = cx.spawn(async move |this, cx| {
            while let Some(first) = receiver.next().await {
                cx.background_executor().timer(debounce).await;
                let mut work_tree = first;
                while let Ok(more) = receiver.try_recv() {
                    // A build can write thousands; a sample is enough.
                    if work_tree.len() < TOUCHED_SAMPLE {
                        work_tree.extend(more);
                    }
                }
                let refreshed = this.update(cx, |model, cx| {
                    model.note_work_tree_paths(&work_tree, cx);
                    model.refresh(cx);
                });
                if refreshed.is_err() {
                    break;
                }
            }
        });
        Some(Self {
            _watcher: watcher,
            _task: task,
        })
    }
}

/// How many changed paths a batch keeps for local history.
const TOUCHED_SAMPLE: usize = 512;

/// Where a repository's files are, with links resolved as events have them.
struct Places {
    root: PathBuf,
    /// The git dir its worktrees share.
    git_dir: PathBuf,
}

impl Places {
    /// A worktree can be inside the bare repository it belongs to, and its
    /// files aren't Git's own.
    fn in_git_dir(&self, path: &Path) -> bool {
        let inside = self.root != self.git_dir && self.root.starts_with(&self.git_dir);
        path.starts_with(&self.git_dir) && !(inside && path.starts_with(&self.root))
    }

    fn is_relevant(&self, path: &Path) -> bool {
        if self.in_git_dir(path) {
            is_relevant(path, &self.git_dir)
        } else {
            path.extension().is_none_or(|ext| ext != "lock")
        }
    }
}

/// Object writes and lock files never change what a snapshot shows by
/// themselves; the ref or index update that follows does.
fn is_relevant(path: &Path, git_dir: &Path) -> bool {
    if path.extension().is_some_and(|ext| ext == "lock") {
        return false;
    }
    if let Ok(inside) = path.strip_prefix(git_dir) {
        if is_test_run(inside) {
            return false;
        }
        // A linked worktree's own folder holds what a git dir does.
        let mut parts = inside.components();
        let inside = match (parts.next(), parts.next()) {
            (Some(first), Some(_))
                if first.as_os_str() == "worktrees" && parts.as_path() != Path::new("") =>
            {
                parts.as_path()
            }
            _ => inside,
        };
        let first: PathBuf = inside.components().take(1).collect();
        let Some(first) = first.to_str() else {
            return true;
        };
        // Bonsai's own function-context attributes, local history and
        // pull requests' hidden heads change no snapshot: a pull
        // request fetched as it is opened mustn't read the whole
        // repository again.
        return !matches!(first, "objects" | "logs" | "lfs")
            && first != bonsai_git::PULL_HEADS_FILE
            && !first.starts_with("bonsai-function-context.")
            && !first.starts_with(bonsai_git::SCRATCH_PREFIX)
            && !inside.starts_with(bonsai_git::HISTORY_REFS)
            && !inside.starts_with(bonsai_git::PULL_REFS)
            // The folder both are in, made with the first of either.
            && inside != Path::new("refs/bonsai")
            && !is_test_run(inside);
    }
    true
}

/// What testing commits writes: its results, its saved command and the
/// test worktree's record, which a checkout per commit keeps changing.
fn is_test_run(inside: &Path) -> bool {
    let mut parts = inside
        .components()
        .map(|part| part.as_os_str().to_string_lossy());
    match (parts.next().as_deref(), parts.next().as_deref()) {
        (Some("bonsai"), Some(name)) => name.starts_with("test"),
        (Some("worktrees"), Some(name)) => name.starts_with(bonsai_git::TEST_WORKTREE_PREFIX),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_relevant;
    use std::path::Path;

    #[test]
    fn ignores_objects_logs_and_locks() {
        let git_dir = Path::new("/r/.git");
        assert!(is_relevant(Path::new("/r/src/main.rs"), git_dir));
        assert!(is_relevant(Path::new("/r/.git/index"), git_dir));
        assert!(is_relevant(Path::new("/r/.git/refs/heads/main"), git_dir));
        assert!(!is_relevant(Path::new("/r/.git/objects/ab/cdef"), git_dir));
        assert!(!is_relevant(Path::new("/r/.git/logs/HEAD"), git_dir));
        assert!(!is_relevant(Path::new("/r/.git/index.lock"), git_dir));
        assert!(!is_relevant(
            Path::new("/r/.git/bonsai-function-context.gitattributes"),
            git_dir
        ));
        assert!(!is_relevant(
            Path::new("/r/.git/refs/bonsai/history/main/000000001000"),
            git_dir
        ));
        assert!(!is_relevant(
            Path::new("/r/.git/bonsai/test-results/ab12/cd34"),
            git_dir
        ));
        assert!(!is_relevant(
            Path::new("/r/.git/worktrees/bonsai-test-r/HEAD"),
            git_dir
        ));
        assert!(is_relevant(
            Path::new("/r/.git/worktrees/feature/HEAD"),
            git_dir
        ));
        // What a linked worktree keeps to itself, as in the main one.
        for (path, relevant) in [
            ("index", true),
            ("logs/HEAD", false),
            ("bonsai-history-42.index", false),
            ("bonsai/test-results/ab12/cd34", false),
        ] {
            let path = Path::new("/r/.git/worktrees/feature").join(path);
            assert_eq!(is_relevant(&path, git_dir), relevant, "{path:?}");
        }
        assert!(is_relevant(
            Path::new("/r/.git/bonsai/got-stashes"),
            git_dir
        ));
        assert!(!is_relevant(
            Path::new("/r/.git/bonsai-history-42.index"),
            git_dir
        ));
    }

    /// Before, a pull request's head fetched as it was opened read the
    /// whole repository again.
    #[test]
    fn ignores_pull_requests_hidden_heads() {
        let git_dir = Path::new("/r/.git");
        for path in [
            "/r/.git/refs/bonsai/pull/7/head",
            "/r/.git/refs/bonsai/pull/7/base",
            "/r/.git/refs/bonsai/pull/7",
            "/r/.git/refs/bonsai/pull",
            "/r/.git/refs/bonsai",
            "/r/.git/bonsai-pull-heads",
        ] {
            assert!(!is_relevant(Path::new(path), git_dir), "{path}");
        }
        // Other refs still count, a branch named alike included.
        assert!(is_relevant(
            Path::new("/r/.git/refs/heads/bonsai/pull/7/head"),
            git_dir
        ));
        assert!(is_relevant(Path::new("/r/.git/refs/pull/7/head"), git_dir));
        assert!(is_relevant(Path::new("/r/.git/packed-refs"), git_dir));
    }

    #[test]
    fn a_worktree_inside_its_bare_repository_has_files_of_its_own() {
        let places = super::Places {
            root: "/r.git/main".into(),
            git_dir: "/r.git".into(),
        };
        for path in ["/r.git/main/a.txt", "/r.git/main/logs/a.txt"] {
            assert!(!places.in_git_dir(Path::new(path)), "{path}");
            assert!(places.is_relevant(Path::new(path)), "{path}");
        }
        assert!(places.in_git_dir(Path::new("/r.git/refs/heads/main")));
        assert!(!places.is_relevant(Path::new("/r.git/objects/ab/cdef")));
        // A bare repository opened by itself is all git dir.
        let bare = super::Places {
            root: "/r.git".into(),
            git_dir: "/r.git".into(),
        };
        assert!(!bare.is_relevant(Path::new("/r.git/logs/HEAD")));
    }

    /// A branch made or fetched elsewhere lands in the main repository's
    /// git dir, which a linked worktree isn't in.
    #[gpui_kit::test]
    fn a_linked_worktree_sees_the_shared_refs_change(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let git = bonsai_git::Git::locate(None).unwrap();
        let main = dir.path().join("main");
        let linked = dir.path().join("linked");
        bonsai_git::Repository::init(&git, &main, Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(&main))
                .unwrap();
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        run(&[
            "commit",
            "-q",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "base",
        ]);
        run(&["worktree", "add", "-q", linked.to_str().unwrap()]);
        let repository = bonsai_git::Repository::open(&git, &linked).unwrap();
        let model = cx.new(|cx| super::RepositoryModel::new(repository, true, cx));
        cx.run_until_parked();
        run(&["branch", "made-elsewhere"]);
        let started = std::time::Instant::now();
        loop {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            let seen = model.read_with(cx, |model, _| {
                let branches = &model.snapshot().unwrap().branches;
                branches.iter().any(|b| b.name == "made-elsewhere")
            });
            if seen {
                break;
            }
            assert!(
                started.elapsed().as_secs() < 20,
                "the new branch never showed"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
