use std::path::Path;

use bonsai_git::{Git, READABLE_KINDS, Repository, readable_kind_for};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

#[test]
fn turns_readable_diffs_on_and_off_for_this_clone_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::create_dir_all(root.join("App")).unwrap();
    std::fs::write(root.join("App/Info.plist"), b"bplist00\x00\x01").unwrap();
    std::fs::write(root.join("App/Settings.PLIST"), b"bplist00\x00\x02").unwrap();
    std::fs::write(root.join("Localizable.strings"), b"\xff\xfe\"\x00").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "start"]);
    // Someone's own attributes stay as they are.
    std::fs::create_dir_all(root.join(".git/info")).unwrap();
    std::fs::write(root.join(".git/info/attributes"), "*.psd binary\n").unwrap();

    let states = repository.readable_diffs().unwrap();
    assert_eq!(states.len(), READABLE_KINDS.len());
    let plist = states.iter().find(|s| s.kind.id == "plist").unwrap();
    assert!(!plist.on);
    assert_eq!(plist.files, 2);
    assert_eq!(
        states
            .iter()
            .find(|s| s.kind.id == "strings")
            .unwrap()
            .files,
        1
    );

    repository.set_readable_diff("plist", true).unwrap();
    // Twice is the same as once.
    repository.set_readable_diff("plist", true).unwrap();
    let states = repository.readable_diffs().unwrap();
    assert!(states.iter().find(|s| s.kind.id == "plist").unwrap().on);
    assert!(!states.iter().find(|s| s.kind.id == "strings").unwrap().on);
    assert_eq!(
        std::fs::read_to_string(root.join(".git/info/attributes")).unwrap(),
        "*.psd binary\n# Bonsai: readable diffs for plist\n*.plist diff=bonsai-plist\n"
    );
    assert!(run(root, &["config", "diff.bonsai-plist.textconv"]).contains("plutil -convert xml1"));
    assert!(repository.readable_diff_on("plist"));
    assert!(!repository.readable_diff_on("strings"));
    assert_eq!(
        run(root, &["check-attr", "diff", "--", "App/Info.plist"]).trim(),
        "App/Info.plist: diff: bonsai-plist"
    );
    // Nothing to commit.
    assert_eq!(run(root, &["status", "--porcelain"]), "");
    let converters = repository
        .text_converters(&["App/Info.plist".into()])
        .unwrap();
    assert_eq!(converters.len(), 1);

    repository.set_readable_diff("plist", false).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".git/info/attributes")).unwrap(),
        "*.psd binary\n"
    );
    assert!(
        !git()
            .run_unchecked(
                &git()
                    .command(["config", "--get-regexp", "^diff\\."])
                    .cwd(root)
            )
            .unwrap()
            .status
            .success()
    );
    assert!(repository.set_readable_diff("nope", true).is_err());
}

#[test]
fn matches_kinds_by_file_name() {
    assert_eq!(
        readable_kind_for(Path::new("A/Info.PLIST")).map(|k| k.id),
        Some("plist")
    );
    assert_eq!(
        readable_kind_for(Path::new("x.strings")).map(|k| k.id),
        Some("strings")
    );
    assert_eq!(readable_kind_for(Path::new("plist")), None);
    assert_eq!(readable_kind_for(Path::new("a.png")), None);
}

#[test]
fn never_stops_a_diff_and_passes_text_through() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::write(root.join("Text.plist"), "<plist>\n<key>a</key>\n</plist>\n").unwrap();
    std::fs::write(root.join("Binary.plist"), b"bplist00\x00\x01\x02").unwrap();
    std::fs::write(root.join("Empty.plist"), b"").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "start"]);
    repository.set_readable_diff("plist", true).unwrap();
    std::fs::write(root.join("Text.plist"), "<plist>\n<key>b</key>\n</plist>\n").unwrap();
    std::fs::write(root.join("Binary.plist"), b"bplist00\x00\x01\x03").unwrap();
    std::fs::write(root.join("Empty.plist"), b"").unwrap();
    std::fs::remove_file(root.join("Empty.plist")).unwrap();
    // A file no converter can read: this needs plutil, so on Linux it
    // fails like a damaged file would, and shows a checksum instead.
    let diff = run(root, &["diff"]);
    assert!(diff.contains("-<key>a</key>\n+<key>b</key>"), "{diff}");
    if !bonsai_git::tool_available("plutil") {
        assert!(
            diff.contains("Bonsai could not show this file as text"),
            "{diff}"
        );
    }
    assert!(diff.contains("Empty.plist"), "{diff}");
    // Text plists stay text as stored.
    assert_eq!(
        repository.blob_is_binary(run(root, &["rev-parse", "HEAD:Text.plist"]).trim()),
        Some(false)
    );
    assert_eq!(
        repository.blob_is_binary(run(root, &["rev-parse", "HEAD:Binary.plist"]).trim()),
        Some(true)
    );
}
