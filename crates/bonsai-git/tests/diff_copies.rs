use std::path::Path;

use bonsai_git::{ApplyMode, DiffOptions, DiffOutput, DiffTarget, Git, Oid, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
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

fn patch(output: DiffOutput) -> String {
    match output {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { .. } => panic!("too large"),
    }
}

#[test]
fn finds_copies_and_renames_past_the_limit_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "-q", "-b", "main"]);
    let body = "line\n".repeat(40);
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(root.join(name), format!("{name}\n{body}")).unwrap();
    }
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);

    // A copy of an unchanged file.
    std::fs::copy(root.join("a.txt"), root.join("a-copy.txt")).unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Copy"]);
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, root).unwrap();
    let head = Oid::new(run(root, &["rev-parse", "HEAD"]).trim());
    let target = DiffTarget::Commit(head);
    let plain = patch(repository.diff(&target, DiffOptions::default()).unwrap());
    assert!(plain.contains("new file mode"), "{plain}");
    let copies = patch(
        repository
            .diff(
                &target,
                DiffOptions {
                    find_copies: true,
                    ..DiffOptions::default()
                },
            )
            .unwrap(),
    );
    assert!(copies.contains("copy from a.txt"), "{copies}");
    assert!(copies.contains("copy to a-copy.txt"));

    // Renames past the limit: Git gives up, unless told not to.
    run(root, &["config", "diff.renameLimit", "1"]);
    for (from, to) in [("b.txt", "b2.txt"), ("c.txt", "c2.txt")] {
        std::fs::remove_file(root.join(from)).unwrap();
        std::fs::write(root.join(to), format!("{from}\n{body}changed\n")).unwrap();
    }
    run(root, &["add", "-A"]);
    run(root, &["commit", "-qm", "Rename"]);
    let head = Oid::new(run(root, &["rev-parse", "HEAD"]).trim());
    let target = DiffTarget::Commit(head);
    let (output, skipped) = repository
        .diff_noting(&target, DiffOptions::default())
        .unwrap();
    assert!(skipped);
    assert!(!patch(output).contains("rename from"));
    let (output, skipped) = repository
        .diff_noting(
            &target,
            DiffOptions {
                unlimited_renames: true,
                ..DiffOptions::default()
            },
        )
        .unwrap();
    assert!(!skipped);
    assert!(patch(output).contains("rename from b.txt"));
}

#[test]
fn lines_of_a_copied_file_can_be_undone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "-q", "-b", "main"]);
    let body = "line\n".repeat(40);
    std::fs::write(root.join("a.txt"), format!("a\n{body}")).unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);
    std::fs::write(root.join("d.txt"), format!("a\n{body}extra\n")).unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Copy"]);

    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, root).unwrap();
    let head = Oid::new(run(root, &["rev-parse", "HEAD"]).trim());
    let copies = patch(
        repository
            .diff(
                &DiffTarget::Commit(head),
                DiffOptions {
                    find_copies: true,
                    ..DiffOptions::default()
                },
            )
            .unwrap(),
    );
    assert!(copies.contains("copy to d.txt"), "{copies}");
    let hunks = bonsai_git::PatchHunks::new(&copies);
    let (from, to) = hunks.file("d.txt")[0];
    // Applying lines of a copy forward creates the copy.
    let apply = bonsai_git::partial_patch(&copies, "d.txt", from, to, ApplyMode::Apply).unwrap();
    assert!(apply.contains("copy from a.txt"), "{apply}");
    let undo = bonsai_git::partial_patch(&copies, "d.txt", from, to, ApplyMode::Discard).unwrap();
    assert!(!undo.contains("copy from"), "{undo}");
    repository.apply_patch(&undo, ApplyMode::Discard).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("d.txt")).unwrap(),
        format!("a\n{body}")
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        format!("a\n{body}")
    );
}
