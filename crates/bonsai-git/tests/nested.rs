use std::path::{Path, PathBuf};

use bonsai_git::{Git, NestedRepository, Repository};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn setup() -> (tempfile::TempDir, PathBuf, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    git(dir.path(), &["init", "-q", root.to_str().unwrap()]);
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    // A library cloned inside it, with a remote of its own.
    let lib = root.join("vendor/lib");
    std::fs::create_dir_all(&lib).unwrap();
    git(&lib, &["init", "-q"]);
    std::fs::write(lib.join("lib.rs"), "fn x() {}\n").unwrap();
    git(&lib, &["add", "."]);
    git(&lib, &["commit", "-qm", "Lib"]);
    git(
        &lib,
        &["remote", "add", "origin", "https://example.com/lib.git"],
    );
    let repository = Repository::open(&Git::locate(None).unwrap(), &root).unwrap();
    (dir, root, repository)
}

fn staged(root: &Path) -> String {
    git(root, &["diff", "--cached", "--name-only"])
}

#[test]
fn stages_around_a_repository_inside() {
    let (_dir, root, repository) = setup();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    std::fs::write(root.join("vendor/notes.md"), "n\n").unwrap();

    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        repository.nested_repositories(&snapshot.changes, &snapshot.submodules),
        [NestedRepository {
            path: PathBuf::from("vendor/lib"),
            url: Some("https://example.com/lib.git".into()),
            staged: false,
        }]
    );

    // Staging the folder above it, or everything, leaves it out.
    repository.stage(&[PathBuf::from("vendor")]).unwrap();
    assert_eq!(staged(&root), "vendor/notes.md\n");
    repository.stage_all().unwrap();
    assert_eq!(staged(&root), "b.txt\nvendor/notes.md\n");
    // Asking for it alone says why not.
    let error = repository
        .stage(&[PathBuf::from("vendor/lib/")])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("vendor/lib is a repository of its own"),
        "{error}"
    );
}

#[test]
fn adds_one_staged_by_mistake_as_a_submodule() {
    let (_dir, root, repository) = setup();
    // As a plain `git add` does, with a warning nobody reads.
    git(&root, &["add", "vendor/lib"]);
    let snapshot = repository.snapshot().unwrap();
    let nested = repository.nested_repositories(&snapshot.changes, &snapshot.submodules);
    assert_eq!(nested.len(), 1);
    assert!(nested[0].staged);

    repository
        .add_nested_as_submodule(Path::new("vendor/lib"), "https://example.com/lib.git")
        .unwrap();
    let modules = std::fs::read_to_string(root.join(".gitmodules")).unwrap();
    assert!(modules.contains("path = vendor/lib"), "{modules}");
    assert!(
        modules.contains("url = https://example.com/lib.git"),
        "{modules}"
    );
    assert!(root.join("vendor/lib/lib.rs").exists(), "left in place");
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        repository.nested_repositories(&snapshot.changes, &snapshot.submodules),
        []
    );
}
