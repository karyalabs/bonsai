use std::path::Path;

use bonsai_git::{Git, Repository};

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

#[test]
fn a_stash_goes_to_another_clone_through_the_remote() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let remote = base.join("remote.git");
    std::fs::create_dir(&remote).unwrap();
    run(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let (laptop, desktop) = (base.join("laptop"), base.join("desktop"));
    std::fs::create_dir(&laptop).unwrap();
    run(&laptop, &["init", "-q", "-b", "main"]);
    std::fs::write(laptop.join("a.txt"), "one\n").unwrap();
    run(&laptop, &["add", "."]);
    run(&laptop, &["commit", "-qm", "Start"]);
    run(
        &laptop,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run(&laptop, &["push", "-q", "origin", "main"]);
    run(base, &["clone", "-q", remote.to_str().unwrap(), "desktop"]);
    for clone in [&laptop, &desktop] {
        run(clone, &["config", "user.email", "ada@example.com"]);
    }

    // Two stashes on the laptop, one with an untracked file.
    std::fs::write(laptop.join("a.txt"), "two\n").unwrap();
    run(&laptop, &["stash", "push", "-q", "-m", "First try"]);
    // Stashes are put in order by the second they were made in.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(laptop.join("a.txt"), "three\n").unwrap();
    std::fs::write(laptop.join("new.txt"), "new\n").unwrap();
    run(&laptop, &["stash", "push", "-q", "-u", "-m", "Second try"]);
    let git = Git::locate(None).unwrap();
    let sender = Repository::open(&git, &laptop).unwrap();
    for at in ["stash@{1}", "stash@{0}"] {
        let oid = bonsai_git::Oid::new(run(&laptop, &["rev-parse", at]).trim());
        sender.send_stash("origin", &oid, None, None).unwrap();
        sender.send_stash("origin", &oid, None, None).unwrap();
    }

    let receiver = Repository::open(&git, &desktop).unwrap();
    assert_eq!(receiver.get_stashes("origin", None, None).unwrap(), 2);
    assert_eq!(
        run(&desktop, &["stash", "list", "--format=%gs"]),
        "On main: Second try\nOn main: First try\n"
    );
    // Nothing new the second time, nor after dropping one here.
    assert!(receiver.get_stashes("origin", None, None).is_err());
    run(&desktop, &["stash", "drop", "-q"]);
    assert!(receiver.get_stashes("origin", None, None).is_err());
    run(&desktop, &["stash", "apply", "-q"]);
    assert_eq!(
        std::fs::read_to_string(desktop.join("a.txt")).unwrap(),
        "two\n"
    );
    // The sender doesn't get its own back.
    assert!(sender.get_stashes("origin", None, None).is_err());
    assert_eq!(
        run(&desktop, &["for-each-ref", "refs/bonsai/incoming-stashes/"]),
        ""
    );

    // A teammate's stashes and anything that isn't a stash stay apart,
    // even a merge commit.
    let head = run(&laptop, &["rev-parse", "HEAD"]);
    run(&laptop, &["switch", "-qc", "side"]);
    run(&laptop, &["commit", "-q", "--allow-empty", "-m", "Side"]);
    run(&laptop, &["switch", "-q", "main"]);
    run(
        &laptop,
        &["merge", "-q", "--no-ff", "-m", "Merge side", "side"],
    );
    run(
        &laptop,
        &[
            "push",
            "-q",
            "origin",
            "main:refs/stashes/ada.example.com/merge",
        ],
    );
    run(
        &remote,
        &[
            "update-ref",
            "refs/stashes/grace.example.com/x",
            head.trim(),
        ],
    );
    run(
        &remote,
        &[
            "update-ref",
            "refs/stashes/ada.example.com/junk",
            head.trim(),
        ],
    );
    assert!(receiver.get_stashes("origin", None, None).is_err());

    assert_eq!(sender.remove_sent_stashes("origin").unwrap(), 4);
    assert_eq!(
        run(
            &remote,
            &["for-each-ref", "--format=%(refname)", "refs/stashes/"]
        ),
        "refs/stashes/grace.example.com/x\n"
    );
    assert_eq!(sender.remove_sent_stashes("origin").unwrap(), 0);
}

#[test]
fn a_stash_with_untracked_files_brings_them() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let remote = base.join("remote.git");
    std::fs::create_dir(&remote).unwrap();
    run(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let one = base.join("one");
    std::fs::create_dir(&one).unwrap();
    run(&one, &["init", "-q", "-b", "main"]);
    std::fs::write(one.join("a.txt"), "one\n").unwrap();
    run(&one, &["add", "."]);
    run(&one, &["commit", "-qm", "Start"]);
    run(&one, &["remote", "add", "origin", remote.to_str().unwrap()]);
    run(&one, &["push", "-q", "origin", "main"]);
    run(base, &["clone", "-q", remote.to_str().unwrap(), "two"]);
    run(&one, &["config", "user.email", "ada@example.com"]);
    run(
        &base.join("two"),
        &["config", "user.email", "ada@example.com"],
    );
    std::fs::write(one.join("new.txt"), "new\n").unwrap();
    run(&one, &["stash", "push", "-q", "-u", "-m", "Notes"]);
    let git = Git::locate(None).unwrap();
    let oid = bonsai_git::Oid::new(run(&one, &["rev-parse", "stash@{0}"]).trim());
    Repository::open(&git, &one)
        .unwrap()
        .send_stash("origin", &oid, None, None)
        .unwrap();
    let two = base.join("two");
    assert_eq!(
        Repository::open(&git, &two)
            .unwrap()
            .get_stashes("origin", None, None)
            .unwrap(),
        1
    );
    run(&two, &["stash", "pop", "-q"]);
    assert_eq!(
        std::fs::read_to_string(two.join("new.txt")).unwrap(),
        "new\n"
    );
}
