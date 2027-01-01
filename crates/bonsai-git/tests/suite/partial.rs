use std::path::Path;

use bonsai_git::{Git, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn make_origin(base: &Path) -> std::path::PathBuf {
    let origin = base.join("origin");
    std::fs::create_dir(&origin).unwrap();
    run(&origin, &["init", "-q", "-b", "main"]);
    run(&origin, &["config", "uploadpack.allowFilter", "true"]);
    run(
        &origin,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    for version in ["one", "two", "three"] {
        std::fs::write(origin.join("a.txt"), format!("{version}\n")).unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-qm", version]);
    }
    run(&origin, &["switch", "-qc", "side"]);
    std::fs::write(origin.join("b.txt"), "side\n").unwrap();
    run(&origin, &["add", "."]);
    run(&origin, &["commit", "-qm", "side"]);
    run(&origin, &["switch", "-q", "main"]);
    origin
}

fn clone(base: &Path, origin: &Path, filter: &str, name: &str) -> std::path::PathBuf {
    let url = format!("file://{}", origin.display());
    run(
        base,
        &[
            "clone",
            "-q",
            &format!("--filter={filter}"),
            "--no-local",
            &url,
            name,
        ],
    );
    base.join(name)
}

#[test]
fn downloads_what_a_partial_clone_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let origin = make_origin(base);
    let url = format!("file://{}", origin.display());
    run(
        base,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-local",
            &url,
            "clone",
        ],
    );
    let clone = base.join("clone");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();
    let full = Repository::open(&git, &origin).unwrap();
    assert_eq!(full.missing_files(&[], None).unwrap(), None);
    assert_eq!(repository.promisor_remotes().unwrap(), ["origin"]);

    // main's older versions of a.txt, and side's b.txt.
    let missing = repository
        .missing_files(&["HEAD".to_owned()], None)
        .unwrap()
        .unwrap();
    assert_eq!(missing.objects.len(), 2);
    repository.download_missing(&missing, None, None).unwrap();
    assert_eq!(
        repository
            .missing_files(&["HEAD".to_owned()], None)
            .unwrap()
            .unwrap()
            .objects,
        []
    );
    assert_eq!(
        repository
            .missing_files(&[], None)
            .unwrap()
            .unwrap()
            .objects
            .len(),
        1
    );

    repository.make_full_clone(None, None).unwrap();
    assert_eq!(repository.promisor_remotes().unwrap(), Vec::<String>::new());
    assert_eq!(repository.missing_files(&[], None).unwrap(), None);
    let filter = std::process::Command::new("git")
        .args(["config", "--get", "remote.origin.partialclonefilter"])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(!filter.status.success());
}

#[test]
fn a_full_clone_keeps_what_only_reflogs_and_the_index_reach() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let origin = make_origin(base);
    let clone = clone(base, &origin, "blob:none", "clone");
    // b.txt's contents are now reachable only from the reflog and index.
    run(&clone, &["reset", "-q", "--soft", "origin/side"]);
    run(&clone, &["reset", "-q", "--soft", "main"]);
    run(&clone, &["update-ref", "-d", "refs/remotes/origin/side"]);
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();
    repository.make_full_clone(None, None).unwrap();
    assert_eq!(repository.promisor_remotes().unwrap(), Vec::<String>::new());
    run(&clone, &["gc", "-q"]);
    run(&clone, &["fsck", "--no-progress"]);
}

#[test]
fn a_treeless_clone_is_downloaded_folder_by_folder() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let origin = make_origin(base);
    std::fs::create_dir_all(origin.join("deep/er")).unwrap();
    std::fs::write(origin.join("deep/er/c.txt"), "c\n").unwrap();
    run(&origin, &["add", "."]);
    run(&origin, &["commit", "-qm", "deep"]);
    std::fs::write(origin.join("deep/er/c.txt"), "c2\n").unwrap();
    run(&origin, &["commit", "-qam", "deeper"]);
    let clone = clone(base, &origin, "tree:0", "clone");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();
    assert!(
        !repository
            .missing_files(&[], None)
            .unwrap()
            .unwrap()
            .complete
    );
    repository.make_full_clone(None, None).unwrap();
    run(&clone, &["fsck", "--no-progress"]);
}

#[test]
fn reads_promisor_settings_the_way_git_does() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let origin = make_origin(base);
    let clone = clone(base, &origin, "blob:none", "clone");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();
    run(&clone, &["config", "remote.origin.promisor", "1"]);
    assert_eq!(repository.promisor_remotes().unwrap(), ["origin"]);
    // One bad value elsewhere doesn't hide it, and the last value wins.
    run(&clone, &["config", "remote.other.promisor", "banana"]);
    run(
        &clone,
        &["config", "--add", "remote.third.promisor", "true"],
    );
    run(
        &clone,
        &["config", "--add", "remote.third.promisor", "false"],
    );
    assert_eq!(repository.promisor_remotes().unwrap(), ["origin"]);
    run(&clone, &["config", "--unset", "remote.other.promisor"]);
    run(&clone, &["config", "--unset-all", "remote.third.promisor"]);
    run(&clone, &["config", "--unset", "remote.origin.promisor"]);
    run(&clone, &["config", "core.repositoryformatversion", "1"]);
    run(&clone, &["config", "extensions.partialClone", "origin"]);
    assert_eq!(repository.promisor_remotes().unwrap(), ["origin"]);
    assert!(
        repository
            .missing_files(&[], None)
            .unwrap()
            .unwrap()
            .complete
    );
    repository.make_full_clone(None, None).unwrap();
    assert_eq!(repository.promisor_remotes().unwrap(), Vec::<String>::new());
    run(&clone, &["fsck", "--no-progress"]);
}
