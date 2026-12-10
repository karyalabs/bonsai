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
        let git_dir = repository.git_dir().to_path_buf();
        let filter_dir = git_dir.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = event
                    && event
                        .paths
                        .iter()
                        .any(|path| is_relevant(path, &filter_dir))
                {
                    // Work tree files that changed, for local history.
                    let work_tree: Vec<PathBuf> = event
                        .paths
                        .iter()
                        .filter(|path| !path.starts_with(&filter_dir))
                        .cloned()
                        .collect();
                    let _ = sender.unbounded_send(work_tree);
                }
            })
            .ok()?;
        watcher
            .watch(repository.root(), RecursiveMode::Recursive)
            .ok()?;
        if !git_dir.starts_with(repository.root()) {
            // A linked worktree's git dir lives elsewhere.
            watcher.watch(&git_dir, RecursiveMode::Recursive).ok()?;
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

/// Object writes and lock files never change what a snapshot shows by
/// themselves; the ref or index update that follows does.
fn is_relevant(path: &Path, git_dir: &Path) -> bool {
    if path.extension().is_some_and(|ext| ext == "lock") {
        return false;
    }
    if let Ok(inside) = path.strip_prefix(git_dir) {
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
}
