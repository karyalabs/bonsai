use std::path::Path;

use bonsai_git::{Git, NotesGot, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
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

fn open(dir: &Path) -> Repository {
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, dir).unwrap();
    run(dir, &["config", "user.name", "Ada"]);
    run(dir, &["config", "user.email", "ada@example.com"]);
    repository
}

#[test]
fn shares_notes_and_keeps_both_sides_lines() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let remote = base.join("remote.git");
    run(base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    let laptop = base.join("laptop");
    run(base, &["init", "-q", "-b", "main", "laptop"]);
    run(&laptop, &["commit", "-q", "--allow-empty", "-m", "one"]);
    run(&laptop, &["commit", "-q", "--allow-empty", "-m", "two"]);
    run(
        &laptop,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run(&laptop, &["push", "-q", "origin", "main"]);
    run(base, &["clone", "-q", remote.to_str().unwrap(), "desktop"]);
    let desktop = base.join("desktop");
    let laptop_repo = open(&laptop);
    let desktop_repo = open(&desktop);

    assert!(!laptop_repo.has_notes().unwrap());
    assert_eq!(
        desktop_repo.get_notes("origin", None, None).unwrap(),
        NotesGot::NoneThere
    );
    assert!(laptop_repo.send_notes("origin", None, None).is_err());

    run(
        &laptop,
        &["notes", "add", "-m", "Deployed\nto staging", "HEAD"],
    );
    run(&laptop, &["notes", "add", "-m", "First", "HEAD~"]);
    assert_eq!(
        laptop_repo.send_notes("origin", None, None).unwrap(),
        NotesGot::NoneThere
    );
    assert_eq!(
        desktop_repo.get_notes("origin", None, None).unwrap(),
        NotesGot::Merged { combined: 0 }
    );
    assert_eq!(
        run(&desktop, &["notes", "show", "HEAD"]),
        "Deployed\nto staging\n"
    );
    assert_eq!(
        desktop_repo.get_notes("origin", None, None).unwrap(),
        NotesGot::UpToDate
    );
    assert_eq!(
        run(&desktop, &["config", "notes.rewriteRef"]).trim(),
        "refs/notes/commits"
    );

    // Both change the same note; each also changes a different one.
    run(
        &laptop,
        &["notes", "append", "-m", "and production", "HEAD"],
    );
    run(
        &desktop,
        &["notes", "append", "-m", "Zebra check passed", "HEAD"],
    );
    run(&desktop, &["notes", "append", "-m", "More", "HEAD~"]);
    laptop_repo.send_notes("origin", None, None).unwrap();
    assert_eq!(
        desktop_repo.send_notes("origin", None, None).unwrap(),
        NotesGot::Merged { combined: 1 }
    );
    let merged = run(&desktop, &["notes", "show", "HEAD"]);
    // In order, not sorted, and the shared lines once.
    assert_eq!(
        merged,
        "Deployed\nto staging\n\nZebra check passed\nand production\n"
    );
    assert_eq!(
        run(&desktop, &["notes", "show", "HEAD~"]),
        "First\n\nMore\n"
    );
    laptop_repo.get_notes("origin", None, None).unwrap();
    assert_eq!(run(&laptop, &["notes", "show", "HEAD"]), merged);
}

#[test]
fn keeps_shared_notes_apart_and_reports_real_failures() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let remote = base.join("remote.git");
    run(base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    let laptop = base.join("laptop");
    run(base, &["init", "-q", "-b", "main", "laptop"]);
    run(&laptop, &["commit", "-q", "--allow-empty", "-m", "one"]);
    run(
        &laptop,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run(&laptop, &["push", "-q", "origin", "main"]);
    run(base, &["clone", "-q", remote.to_str().unwrap(), "desktop"]);
    let desktop = base.join("desktop");
    let laptop_repo = open(&laptop);
    let desktop_repo = open(&desktop);

    run(&laptop, &["notes", "add", "-m", "text", "HEAD"]);
    laptop_repo.send_notes("origin", None, None).unwrap();
    // The sender keeps notes on rewritten commits too.
    assert_eq!(
        run(&laptop, &["config", "notes.rewriteRef"]).trim(),
        "refs/notes/commits"
    );
    desktop_repo.get_notes("origin", None, None).unwrap();
    // Outside refs/notes/, so a displayRef glob shows each note once.
    run(&desktop, &["config", "notes.displayRef", "refs/notes/*"]);
    assert_eq!(run(&desktop, &["log", "-1", "--format=%N"]).trim(), "text");
    run(
        &desktop,
        &["rev-parse", "--verify", "refs/remote-notes/origin/commits"],
    );

    // A binary note changed on both sides keeps this side's version.
    run(
        &laptop,
        &["notes", "add", "-f", "-m", "laptop\u{1}", "HEAD"],
    );
    std::fs::write(base.join("binary"), b"desk\0top").unwrap();
    run(
        &desktop,
        &[
            "notes",
            "add",
            "-f",
            "-F",
            base.join("binary").to_str().unwrap(),
            "HEAD",
        ],
    );
    laptop_repo.send_notes("origin", None, None).unwrap();
    assert_eq!(
        desktop_repo.get_notes("origin", None, None).unwrap(),
        NotesGot::Merged { combined: 0 }
    );

    let kept = std::process::Command::new("git")
        .args(["notes", "show", "HEAD"])
        .current_dir(&desktop)
        .output()
        .unwrap()
        .stdout;
    assert_eq!(kept, b"desk\0top\n");

    // Without an identity, Git's own message comes through.
    run(&laptop, &["notes", "append", "-m", "more", "HEAD"]);
    laptop_repo.send_notes("origin", None, None).unwrap();
    run(&desktop, &["notes", "append", "-m", "mine", "HEAD"]);
    run(&desktop, &["config", "--unset", "user.name"]);
    run(&desktop, &["config", "--unset", "user.email"]);
    // Nor one from this machine: its own settings, or a guess from its name.
    run(&desktop, &["config", "user.useConfigOnly", "true"]);
    let git = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1");
    let failed = Repository::open(&git, &desktop)
        .unwrap()
        .get_notes("origin", None, None)
        .unwrap_err()
        .to_string();
    assert!(!failed.contains("NOTES_MERGE_PARTIAL"), "{failed}");
    assert!(failed.contains("tell me who you are"), "{failed}");
    assert!(
        !desktop.join(".git/NOTES_MERGE_REF").exists(),
        "the failed merge is cleaned up"
    );
}

#[test]
fn a_combined_crlf_note_stays_crlf() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let remote = base.join("remote.git");
    run(base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    let laptop = base.join("laptop");
    run(base, &["init", "-q", "-b", "main", "laptop"]);
    std::fs::write(laptop.join(".gitattributes"), "* text=auto\n").unwrap();
    run(&laptop, &["add", "."]);
    run(&laptop, &["commit", "-q", "-m", "one"]);
    run(
        &laptop,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run(&laptop, &["push", "-q", "origin", "main"]);
    run(base, &["clone", "-q", remote.to_str().unwrap(), "desktop"]);
    let desktop = base.join("desktop");
    let laptop_repo = open(&laptop);
    let desktop_repo = open(&desktop);
    let note = |dir: &Path, text: &str| {
        let file = dir.join("..").join(format!("note-{}", text.len()));
        std::fs::write(&file, text).unwrap();
        // `notes add -F` drops carriage returns; -C keeps a blob as is.
        let blob = run(
            dir,
            &["hash-object", "-w", "--no-filters", file.to_str().unwrap()],
        );
        run(dir, &["notes", "add", "-f", "-C", blob.trim(), "HEAD"]);
    };
    note(&laptop, "a\r\nb\r\n");
    laptop_repo.send_notes("origin", None, None).unwrap();
    desktop_repo.get_notes("origin", None, None).unwrap();
    note(&laptop, "a\r\nb\r\nc\r\n");
    laptop_repo.send_notes("origin", None, None).unwrap();
    note(&desktop, "z\r\na\r\nb\r\n");
    assert_eq!(
        desktop_repo.get_notes("origin", None, None).unwrap(),
        NotesGot::Merged { combined: 1 }
    );
    assert_eq!(
        run(&desktop, &["notes", "show", "HEAD"]),
        "z\r\na\r\nb\r\nc\r\n"
    );
}
