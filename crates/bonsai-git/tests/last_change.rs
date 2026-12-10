use std::path::Path;

use bonsai_git::{CancelToken, Git, Repository, all_last_changes};

fn git(root: &Path, args: &[&str]) -> String {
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
    let git = Git::locate(None).unwrap();
    let output = git.run_unchecked(&git.command(full).cwd(root)).unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    output.stdout_lossy().trim().to_owned()
}

fn commit(root: &Path, files: &[(&str, &str)], message: &str, at: i64) -> String {
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(root, &["add", "-A"]);
    let date = format!("{at} +0000");
    let git_bin = Git::locate(None).unwrap();
    let output = git_bin
        .run_unchecked(
            &git_bin
                .command([
                    "-c",
                    "user.name=Ada",
                    "-c",
                    "user.email=ada@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-qm",
                    message,
                ])
                .cwd(root)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date),
        )
        .unwrap();
    assert!(output.status.success());
    git(root, &["rev-parse", "HEAD"])
}

#[test]
fn finds_the_newest_change_of_each_file_and_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    let start = commit(
        root,
        &[
            ("README.md", "hi\n"),
            ("src/main.rs", "fn main() {}\n"),
            ("src/ui/view.rs", "// view\n"),
            ("docs/guide.md", "guide\n"),
        ],
        "Start",
        1_700_000_000,
    );
    let view = commit(
        root,
        &[("src/ui/view.rs", "// view 2\n")],
        "Polish the view",
        1_700_100_000,
    );
    // A change on a merged branch counts, not the merge.
    git(root, &["switch", "-qc", "side"]);
    let side = commit(
        root,
        &[("docs/guide.md", "guide 2\n")],
        "Rewrite the guide",
        1_700_200_000,
    );
    git(root, &["switch", "-q", "main"]);
    commit(
        root,
        &[("README.md", "hello\n")],
        "Say hello",
        1_700_300_000,
    );
    git(root, &["merge", "-q", "--no-ff", "--no-commit", "side"]);
    // A file the merge itself adds.
    std::fs::write(root.join("merged.txt"), "merged\n").unwrap();
    git(root, &["add", "merged.txt"]);
    git(root, &["commit", "-qm", "Merge side"]);
    // Must not hide the root commit's files.
    git(root, &["config", "log.showRoot", "false"]);
    let merge = git(root, &["rev-parse", "HEAD"]);
    // Only staged: no last change, and the walk still ends.
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    git(root, &["add", "new.txt"]);

    let repo = Repository::open(&Git::locate(None).unwrap(), root).unwrap();
    let all = all_last_changes(&repo, None).unwrap();
    let id = |key: &str| all.get(key).map(|change| change.commit.as_str().to_owned());
    assert_eq!(id("src/main.rs").as_deref(), Some(start.as_str()));
    assert_eq!(id("src/ui/view.rs").as_deref(), Some(view.as_str()));
    assert_eq!(id("src/ui/").as_deref(), Some(view.as_str()));
    assert_eq!(id("src/").as_deref(), Some(view.as_str()));
    assert_eq!(id("docs/guide.md").as_deref(), Some(side.as_str()));
    assert_eq!(id("docs/").as_deref(), Some(side.as_str()));
    assert_eq!(all.get("README.md").unwrap().summary, "Say hello");
    assert_eq!(all.get("src/ui/view.rs").unwrap().author, "Ada");
    assert_eq!(all.get("src/ui/view.rs").unwrap().time, 1_700_100_000);
    assert!(!all.contains_key("new.txt"));
    assert_eq!(id("merged.txt").as_deref(), Some(merge.as_str()));

    // Only what came after an earlier commit.
    let after = {
        let mut after = std::collections::HashMap::new();
        repo.last_changes(None, Some(&view), &CancelToken::new(), |batch| {
            after.extend(batch);
        })
        .unwrap();
        after
    };
    assert!(after.contains_key("README.md"));
    assert!(after.contains_key("docs/guide.md"));
    assert!(!after.contains_key("src/main.rs"));
    assert!(repo.descends_from(&merge, &view));
    assert!(!repo.descends_from(&view, &merge));

    // At an older commit.
    let then = all_last_changes(&repo, Some(&view)).unwrap();
    assert_eq!(
        then.get("docs/guide.md").map(|c| c.commit.as_str()),
        Some(start.as_str())
    );

    // Cancelled before it starts: nothing.
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut any = false;
    repo.last_changes(None, None, &cancel, |_| any = true)
        .unwrap();
    assert!(!any);
}

#[test]
fn an_unborn_branch_has_no_changes() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let repo = Repository::open(&Git::locate(None).unwrap(), dir.path()).unwrap();
    assert!(all_last_changes(&repo, None).unwrap().is_empty());
}
