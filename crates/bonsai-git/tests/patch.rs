//! Partial patches built from real diffs and applied to real repositories.

use std::path::Path;

use bonsai_git::{
    ApplyMode, DiffOptions, DiffOutput, DiffTarget, Git, LinePosition, LineSide, PatchHunks,
    Repository, hunk_changes, partial_patch,
};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

/// A repository with `file.txt` committed as `base`.
fn repo(base: &str) -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        run(dir.path(), &["config", key, value]);
    }
    std::fs::write(dir.path().join("file.txt"), base).unwrap();
    run(dir.path(), &["add", "--all"]);
    run(dir.path(), &["commit", "-qm", "base"]);
    (dir, repository)
}

fn patch(repository: &Repository, target: DiffTarget) -> String {
    match repository.diff(&target, DiffOptions::default()).unwrap() {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { .. } => unreachable!(),
    }
}

fn unstaged(repository: &Repository) -> String {
    patch(repository, DiffTarget::Unstaged(Vec::new()))
}

fn staged(repository: &Repository) -> String {
    patch(repository, DiffTarget::Staged(Vec::new()))
}

/// The file as the index has it.
fn index(root: &Path) -> Vec<u8> {
    git()
        .run(&git().command(["show", ":file.txt"]).cwd(root))
        .unwrap()
        .stdout
}

fn work_tree(root: &Path) -> Vec<u8> {
    std::fs::read(root.join("file.txt")).unwrap()
}

fn old(line: usize) -> LinePosition {
    LinePosition::new(LineSide::Old, line)
}

fn new(line: usize) -> LinePosition {
    LinePosition::new(LineSide::New, line)
}

fn apply(
    repository: &Repository,
    patch: &str,
    from: LinePosition,
    to: LinePosition,
    mode: ApplyMode,
) {
    let partial = partial_patch(patch, "file.txt", from, to, mode).expect("lines are selected");
    repository
        .apply_patch(&partial, mode)
        .unwrap_or_else(|e| panic!("{e}\n{partial}"));
}

#[test]
fn stages_one_of_two_added_lines() {
    let (dir, repository) = repo("a\nb\nc\n");
    std::fs::write(dir.path().join("file.txt"), "a\nX\nb\nY\nc\n").unwrap();
    let diff = unstaged(&repository);
    apply(&repository, &diff, new(4), new(4), ApplyMode::Stage);
    assert_eq!(index(dir.path()), b"a\nb\nY\nc\n");
    // The work tree keeps both.
    assert_eq!(work_tree(dir.path()), b"a\nX\nb\nY\nc\n");
}

#[test]
fn stages_one_of_two_removed_lines() {
    let (dir, repository) = repo("a\nb\nc\nd\ne\n");
    std::fs::write(dir.path().join("file.txt"), "a\nc\ne\n").unwrap();
    let diff = unstaged(&repository);
    apply(&repository, &diff, old(2), old(2), ApplyMode::Stage);
    assert_eq!(index(dir.path()), b"a\nc\nd\ne\n");
}

#[test]
fn stages_a_changed_line_and_leaves_a_later_hunk() {
    let base = (1..=20).fold(String::new(), |mut base, n| {
        base.push_str("line ");
        base.push_str(&n.to_string());
        base.push('\n');
        base
    });
    let (dir, repository) = repo(&base);
    let changed = base
        .replace("line 3\n", "line three\n")
        .replace("line 18\n", "line eighteen\nextra\n");
    std::fs::write(dir.path().join("file.txt"), &changed).unwrap();
    let diff = unstaged(&repository);
    // Select from the removed "line 3" through the added "line three".
    apply(&repository, &diff, old(3), new(3), ApplyMode::Stage);
    assert_eq!(
        index(dir.path()),
        base.replace("line 3\n", "line three\n").as_bytes()
    );

    // The second hunk then stages on its own, after the first moved nothing.
    let diff = unstaged(&repository);
    apply(&repository, &diff, new(19), new(19), ApplyMode::Stage);
    assert_eq!(
        index(dir.path()),
        base.replace("line 3\n", "line three\n")
            .replace("line 18\n", "line 18\nextra\n")
            .as_bytes()
    );
}

#[test]
fn stages_a_line_added_after_a_last_line_without_newline() {
    let (dir, repository) = repo("a\nb");
    std::fs::write(dir.path().join("file.txt"), "a\nb\nc\nd\n").unwrap();
    let diff = unstaged(&repository);
    // Old "b" without newline becomes "b\n" plus "c" and "d": take b and c.
    apply(&repository, &diff, old(2), new(3), ApplyMode::Stage);
    assert_eq!(index(dir.path()), b"a\nb\nc\n");
}

#[test]
fn keeps_crlf_line_endings() {
    let (dir, repository) = repo("a\r\nb\r\nc\r\n");
    std::fs::write(dir.path().join("file.txt"), "a\r\nX\r\nb\r\nc\r\nY\r\n").unwrap();
    let diff = unstaged(&repository);
    apply(&repository, &diff, new(2), new(2), ApplyMode::Stage);
    assert_eq!(index(dir.path()), b"a\r\nX\r\nb\r\nc\r\n");
}

#[test]
fn unstages_some_staged_lines() {
    let (dir, repository) = repo("a\nb\nc\n");
    std::fs::write(dir.path().join("file.txt"), "a\nX\nb\nY\nc\n").unwrap();
    run(dir.path(), &["add", "file.txt"]);
    let diff = staged(&repository);
    apply(&repository, &diff, new(2), new(2), ApplyMode::Unstage);
    assert_eq!(index(dir.path()), b"a\nb\nY\nc\n");
    assert_eq!(work_tree(dir.path()), b"a\nX\nb\nY\nc\n");
}

#[test]
fn discards_some_lines_and_keeps_the_rest() {
    let (dir, repository) = repo("a\nb\nc\nd\n");
    std::fs::write(dir.path().join("file.txt"), "a\nX\nc\nd\nY\n").unwrap();
    let diff = unstaged(&repository);
    // Undo the "b" → "X" change only.
    apply(&repository, &diff, old(2), new(2), ApplyMode::Discard);
    assert_eq!(work_tree(dir.path()), b"a\nb\nc\nd\nY\n");
    assert_eq!(index(dir.path()), b"a\nb\nc\nd\n");
}

#[test]
fn a_selection_of_context_only_builds_nothing() {
    let (dir, repository) = repo("a\nb\nc\n");
    std::fs::write(dir.path().join("file.txt"), "a\nb\nc\nd\n").unwrap();
    let diff = unstaged(&repository);
    assert!(partial_patch(&diff, "file.txt", old(1), old(2), ApplyMode::Stage).is_none());
    assert!(partial_patch(&diff, "other.txt", new(4), new(4), ApplyMode::Stage).is_none());
}

#[test]
fn stages_one_hunk_of_several() {
    let base: String = (1..=20).map(|n| n.to_string() + "\n").collect();
    let (dir, repository) = repo(&base);
    let line = |n: usize, twice: bool| match n {
        2 if twice => "two\n".to_owned(),
        18 => "eighteen\n".to_owned(),
        n => format!("{n}\n"),
    };
    let changed: String = (1..=20).map(|n| line(n, true)).collect();
    std::fs::write(dir.path().join("file.txt"), &changed).unwrap();
    let diff = unstaged(&repository);
    let hunks = hunk_changes(&diff, "file.txt");
    assert_eq!(hunks, [(old(2), new(2)), (old(18), new(18))]);
    assert_eq!(hunk_changes(&diff, "other.txt"), []);

    let (from, to) = hunks[1];
    apply(&repository, &diff, from, to, ApplyMode::Stage);
    let staged: String = (1..=20).map(|n| line(n, false)).collect();
    assert_eq!(index(dir.path()), staged.as_bytes());
}

#[test]
fn saves_a_commit_as_a_patch_and_applies_it_elsewhere() {
    use bonsai_git::{Git, Integration, Repository};
    let git = Git::locate(None).unwrap();
    let make = || {
        let dir = tempfile::tempdir().unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            run(&["config", key, value]);
        }
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-qm", "Start"]);
        (dir, repository)
    };
    let (source, from) = make();
    std::fs::write(source.path().join("a.txt"), "one\ntwo\n").unwrap();
    git.run(
        &git.command(["commit", "-qam", "Add two"])
            .cwd(source.path()),
    )
    .unwrap();
    let file = source.path().join("two.patch");
    from.save_patch("HEAD", &file).unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("Subject: [PATCH] Add two")
    );

    let (target, to) = make();
    assert_eq!(to.apply_patch_file(&file).unwrap(), Integration::Completed);
    let log = git
        .run(
            &git.command(["log", "-1", "--format=%s|%an"])
                .cwd(target.path()),
        )
        .unwrap()
        .stdout_lossy();
    assert_eq!(log, "Add two|Ada Lovelace\n");

    // A plain diff changes the files without committing.
    let (plain_dir, plain) = make();
    let diff = plain_dir.path().join("plain.diff");
    std::fs::write(
        &diff,
        "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n one\n+three\n",
    )
    .unwrap();
    plain.apply_patch_file(&diff).unwrap();
    assert_eq!(
        std::fs::read_to_string(plain_dir.path().join("a.txt")).unwrap(),
        "one\nthree\n"
    );
}

/// A patch of many kinds of file section. `early.txt` removes a line
/// `-- a/later.txt` and adds `diff --git a/later.txt b/later.txt`, so its
/// hunk text holds what looks like `later.txt`'s headers.
const MIXED: &str = "\
diff --git a/early.txt b/early.txt
index 1111111..2222222 100644
--- a/early.txt
+++ b/early.txt
@@ -1,3 +1,3 @@
 one
--- a/later.txt
+diff --git a/later.txt b/later.txt
 three
diff --git a/old name.txt b/new name.txt
similarity index 80%
rename from old name.txt
rename to new name.txt
index 3333333..4444444 100644
--- a/old name.txt
+++ b/new name.txt
@@ -2,0 +3,2 @@ context
+added
+lines
diff --git a/moved.txt b/renamed.txt
similarity index 100%
rename from moved.txt
rename to renamed.txt
diff --git a/image.png b/image.png
index 5555555..6666666 100644
Binary files a/image.png and b/image.png differ
diff --git a/script.sh b/script.sh
old mode 100644
new mode 100755
diff --git a/empty.txt b/empty.txt
new file mode 100644
index 0000000..e69de29
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 7777777..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-first
-second
diff --git a/later.txt b/later.txt
index 8888888..9999999 100644
--- a/later.txt
+++ b/later.txt
@@ -1,2 +1,2 @@
-before
+after
 kept
@@ -10,2 +10,3 @@ fn tail
 ten
+eleven
 twelve
diff --git \"a/tab\\there.txt\" \"b/tab\\there.txt\"
new file mode 100644
index 0000000..aaaaaaa
--- /dev/null
+++ \"b/tab\\there.txt\"
@@ -0,0 +1 @@
+new
";

#[test]
fn hunks_of_every_file_match_asking_file_by_file() {
    let hunks = PatchHunks::new(MIXED);
    for path in [
        "early.txt",
        "old name.txt",
        "new name.txt",
        "moved.txt",
        "renamed.txt",
        "image.png",
        "script.sh",
        "empty.txt",
        "gone.txt",
        "later.txt",
        "tab\there.txt",
        "missing.txt",
    ] {
        assert_eq!(hunks.file(path), hunk_changes(MIXED, path), "{path}");
    }
    assert_eq!(hunks.file("early.txt"), [(old(2), new(2))]);
    assert_eq!(hunks.file("new name.txt"), [(new(3), new(4))]);
    assert_eq!(
        hunks.file("old name.txt"),
        [],
        "a rename is listed by its new name"
    );
    assert_eq!(hunks.file("gone.txt"), [(old(1), old(2))]);
    assert_eq!(
        hunks.file("later.txt"),
        [(old(1), new(1)), (new(11), new(11))],
        "headers inside early.txt's hunk don't count"
    );
    assert_eq!(hunks.file("tab\there.txt"), [(new(1), new(1))]);
    for path in ["renamed.txt", "image.png", "script.sh", "empty.txt"] {
        assert_eq!(hunks.file(path), [], "{path} has no hunks");
    }
    assert_eq!(PatchHunks::new("").file("early.txt"), []);
}

#[test]
fn hunks_of_a_patch_of_thousands_of_files() {
    use std::fmt::Write as _;
    let mut text = String::new();
    for n in 0..5_000 {
        let _ = write!(
            text,
            "diff --git a/dir/{n}.txt b/dir/{n}.txt\n\
             index 1111111..2222222 100644\n\
             --- a/dir/{n}.txt\n\
             +++ b/dir/{n}.txt\n\
             @@ -1,3 +1,3 @@\n line\n-old {n}\n+new {n}\n line\n\
             @@ -20,2 +20,3 @@\n line\n+added\n line\n"
        );
    }
    let hunks = PatchHunks::new(&text);
    for n in [0, 1, 2_500, 4_999] {
        let path = format!("dir/{n}.txt");
        assert_eq!(hunks.file(&path), [(old(2), new(2)), (new(21), new(21))]);
        assert_eq!(hunks.file(&path), hunk_changes(&text, &path));
    }
    assert_eq!(hunks.file("dir/5000.txt"), []);
}

/// A blob at `path` in the index, or `None` when the index lacks it.
fn indexed(root: &Path, path: &str) -> Option<Vec<u8>> {
    let output = git()
        .run_unchecked(&git().command(["show", &format!(":{path}")]).cwd(root))
        .unwrap();
    output.status.success().then_some(output.stdout)
}

/// `partial` checked with `git apply --cached --check` (reversed when
/// `reverse`), as a patch Git accepts as it stands.
fn check_cached(root: &Path, partial: &str, reverse: bool) {
    let mut args = vec!["apply", "--cached", "--check", "--recount"];
    if reverse {
        args.push("--reverse");
    }
    args.push("-");
    git()
        .run(
            &git()
                .command(args)
                .cwd(root)
                .stdin(partial.as_bytes().to_vec()),
        )
        .unwrap_or_else(|e| panic!("{e}\n{partial}"));
}

#[test]
fn finds_other_files_hunks_during_a_merge_conflict() {
    let (dir, repository) = repo("x\n");
    let root = dir.path();
    std::fs::write(root.join("m.txt"), "1\n2\n3\n").unwrap();
    std::fs::write(root.join("z.txt"), "x\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "files"]);
    run(root, &["checkout", "-qb", "side"]);
    std::fs::write(root.join("m.txt"), "1\nside\n3\n").unwrap();
    run(root, &["commit", "-qam", "side"]);
    run(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("m.txt"), "1\nmain\n3\n").unwrap();
    run(root, &["commit", "-qam", "main"]);
    let merge = git()
        .run_unchecked(&git().command(["merge", "side"]).cwd(root))
        .unwrap();
    assert!(!merge.status.success(), "the merge conflicts");
    // `file.txt` sorts before `m.txt`'s `* Unmerged path` line when staged;
    // `z.txt` follows the conflict's `diff --cc` when not.
    std::fs::write(root.join("file.txt"), "x\ny\n").unwrap();
    run(root, &["add", "file.txt"]);
    std::fs::write(root.join("z.txt"), "x\ny\n").unwrap();

    let staged = staged(&repository);
    assert!(staged.contains("* Unmerged path m.txt"), "{staged}");
    assert_eq!(hunk_changes(&staged, "file.txt"), [(new(2), new(2))]);
    assert_eq!(
        PatchHunks::new(&staged).file("file.txt"),
        [(new(2), new(2))]
    );
    assert_eq!(hunk_changes(&staged, "m.txt"), []);

    let unstaged = unstaged(&repository);
    assert!(unstaged.contains("diff --cc m.txt"), "{unstaged}");
    let hunks = PatchHunks::new(&unstaged);
    assert_eq!(hunks.file("z.txt"), [(new(2), new(2))]);
    assert_eq!(
        hunks.file("m.txt"),
        [],
        "a combined diff has no stageable hunks"
    );
    assert!(partial_patch(&unstaged, "m.txt", new(2), new(2), ApplyMode::Stage).is_none());

    let partial = partial_patch(&staged, "file.txt", new(2), new(2), ApplyMode::Unstage).unwrap();
    check_cached(root, &partial, true);
    let partial = partial_patch(&unstaged, "z.txt", new(2), new(2), ApplyMode::Stage).unwrap();
    check_cached(root, &partial, false);
    repository.apply_patch(&partial, ApplyMode::Stage).unwrap();
    assert_eq!(indexed(root, "z.txt").unwrap(), b"x\ny\n");
}

#[cfg(unix)]
#[test]
fn stages_each_half_of_a_file_turned_into_a_symlink() {
    let (dir, repository) = repo("1\n2\n3\n");
    let root = dir.path();
    std::fs::remove_file(root.join("file.txt")).unwrap();
    std::os::unix::fs::symlink("target", root.join("file.txt")).unwrap();
    let diff = unstaged(&repository);
    assert_eq!(diff.matches("diff --git a/file.txt b/file.txt").count(), 2);

    // The deletion's hunk, then the addition's, both under the one path.
    let both = [(old(1), old(3)), (new(1), new(1))];
    assert_eq!(hunk_changes(&diff, "file.txt"), both);
    assert_eq!(PatchHunks::new(&diff).file("file.txt"), both);

    let removal = partial_patch(&diff, "file.txt", old(1), old(3), ApplyMode::Stage).unwrap();
    assert!(removal.contains("deleted file mode 100644"), "{removal}");
    let link = partial_patch(&diff, "file.txt", new(1), new(1), ApplyMode::Stage).unwrap();
    assert!(link.contains("new file mode 120000"), "{link}");
    // A selection across both halves has no one section to stage from.
    assert_eq!(
        partial_patch(&diff, "file.txt", old(2), new(1), ApplyMode::Stage),
        None
    );

    check_cached(root, &removal, false);
    repository.apply_patch(&removal, ApplyMode::Stage).unwrap();
    assert_eq!(indexed(root, "file.txt"), None);
    check_cached(root, &link, false);
    repository.apply_patch(&link, ApplyMode::Stage).unwrap();
    let staged = run(root, &["ls-files", "-s", "file.txt"]);
    assert!(staged.starts_with("120000 "), "{staged}");
    assert_eq!(indexed(root, "file.txt").unwrap(), b"target");
}

#[test]
fn finds_a_renamed_file_by_its_new_name() {
    let (dir, repository) = repo("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n");
    let root = dir.path();
    run(root, &["mv", "file.txt", "moved.txt"]);
    std::fs::write(
        root.join("moved.txt"),
        "a\nb\nX\nc\nd\ne\nf\ng\nh\ni\nj\nY\n",
    )
    .unwrap();
    run(root, &["add", "moved.txt"]);
    let diff = staged(&repository);
    assert!(diff.contains("rename from file.txt"), "{diff}");
    assert_eq!(
        hunk_changes(&diff, "moved.txt"),
        [(new(3), new(3)), (new(12), new(12))]
    );
    assert_eq!(hunk_changes(&diff, "file.txt"), []);

    let partial = partial_patch(&diff, "moved.txt", new(12), new(12), ApplyMode::Unstage).unwrap();
    check_cached(root, &partial, true);
    repository
        .apply_patch(&partial, ApplyMode::Unstage)
        .unwrap();
    assert_eq!(
        indexed(root, "file.txt").unwrap(),
        b"a\nb\nX\nc\nd\ne\nf\ng\nh\ni\nj\n",
        "unstaging a line of a renamed file reverses the rename with it"
    );
}

#[test]
fn finds_swapped_renames_by_their_new_names() {
    let patch = "\
diff --git a/a.txt b/b.txt
similarity index 90%
rename from a.txt
rename to b.txt
index 1111111..2222222 100644
--- a/a.txt
+++ b/b.txt
@@ -1,2 +1,3 @@
 one
+from a
 two
diff --git a/b.txt b/a.txt
similarity index 90%
rename from b.txt
rename to a.txt
index 3333333..4444444 100644
--- a/b.txt
+++ b/a.txt
@@ -5,2 +5,1 @@
 five
-from b
";
    let hunks = PatchHunks::new(patch);
    assert_eq!(hunks.file("a.txt"), [(old(6), old(6))]);
    assert_eq!(hunks.file("b.txt"), [(new(2), new(2))]);
    assert_eq!(hunk_changes(patch, "a.txt"), [(old(6), old(6))]);
    let partial = partial_patch(patch, "a.txt", old(6), old(6), ApplyMode::Stage).unwrap();
    assert!(
        partial.starts_with("diff --git a/b.txt b/a.txt\n"),
        "{partial}"
    );
}

#[test]
fn reads_diffs_whatever_the_diff_settings() {
    let (dir, repository) = repo("a\nb\nc\n");
    let root = dir.path();
    // A nested repository added as a gitlink, so the diff has a submodule.
    let sub = root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    run(&sub, &["init", "-q"]);
    let commit_sub = |message: &str| {
        run(
            &sub,
            &[
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                message,
            ],
        );
    };
    commit_sub("one");
    run(root, &["add", "sub"]);
    run(root, &["commit", "-qm", "sub"]);
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.submodule", "log"),
    ] {
        run(root, &["config", key, value]);
    }
    commit_sub("two");
    std::fs::write(root.join("file.txt"), "a\nX\nb\nY\nc\n").unwrap();

    let diff = unstaged(&repository);
    assert!(diff.contains("--- a/file.txt\n+++ b/file.txt\n"), "{diff}");
    assert!(diff.contains("+Subproject commit "), "{diff}");
    assert_eq!(hunk_changes(&diff, "file.txt"), [(new(2), new(4))]);
    assert_eq!(PatchHunks::new(&diff).file("sub").len(), 1);
    let partial = partial_patch(&diff, "file.txt", new(4), new(4), ApplyMode::Stage).unwrap();
    check_cached(root, &partial, false);
    repository.apply_patch(&partial, ApplyMode::Stage).unwrap();
    assert_eq!(index(root), b"a\nb\nY\nc\n");

    let diff = staged(&repository);
    assert!(diff.contains("--- a/file.txt\n+++ b/file.txt\n"), "{diff}");
    let partial = partial_patch(&diff, "file.txt", new(3), new(3), ApplyMode::Unstage).unwrap();
    check_cached(root, &partial, true);

    std::fs::write(root.join("new.txt"), "fresh\n").unwrap();
    let diff = patch(&repository, DiffTarget::Untracked("new.txt".into()));
    assert!(diff.contains("+++ b/new.txt\n"), "{diff}");
    assert_eq!(hunk_changes(&diff, "new.txt"), [(new(1), new(1))]);

    run(root, &["commit", "-qam", "more"]);
    let head = run(root, &["rev-parse", "HEAD"]);
    let diff = patch(
        &repository,
        DiffTarget::Commit(bonsai_git::Oid::new(head.trim())),
    );
    assert!(diff.contains("--- a/file.txt\n+++ b/file.txt\n"), "{diff}");
    assert!(diff.contains("+Subproject commit "), "{diff}");
}

#[test]
fn reads_paths_quoted_with_control_characters() {
    let (dir, repository) = repo("base\n");
    let root = dir.path();
    let name = "bell\u{7}back\u{8}feed\u{c}tab\u{b}cr\r-\u{e9}.txt";
    std::fs::write(root.join(name), "one\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "odd name"]);
    std::fs::write(root.join(name), "one\ntwo\n").unwrap();

    let diff = unstaged(&repository);
    assert!(
        diff.contains(r#""a/bell\aback\bfeed\ftab\vcr\r-é.txt""#),
        "{diff}"
    );
    assert_eq!(hunk_changes(&diff, name), [(new(2), new(2))]);
    assert_eq!(PatchHunks::new(&diff).file(name), [(new(2), new(2))]);
    let partial = partial_patch(&diff, name, new(2), new(2), ApplyMode::Stage).unwrap();
    check_cached(root, &partial, false);
    repository.apply_patch(&partial, ApplyMode::Stage).unwrap();
    assert_eq!(indexed(root, name).unwrap(), b"one\ntwo\n");
}

#[test]
fn saves_and_applies_a_patch_series() {
    let (dir, repository) = repo("base\n");
    let root = dir.path();
    // Same-second commits, so date order can't be what sorts them.
    for (n, text) in ["one", "two", "three"].iter().enumerate() {
        std::fs::write(root.join(format!("{text}.txt")), text).unwrap();
        run(root, &["add", "--all"]);
        run(
            root,
            &[
                "-c",
                "user.name=Ada",
                "commit",
                "-qm",
                text,
                "--date",
                "2026-12-01T00:00:00",
            ],
        );
        assert_eq!(
            run(root, &["rev-list", "--count", "HEAD"]).trim(),
            (n + 2).to_string()
        );
    }
    // History lists newest first; skip "two".
    let three = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    let one = run(root, &["rev-parse", "HEAD~2"]).trim().to_owned();

    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("patches");
    let files = repository
        .save_patch_series(&[&three, &one], &folder)
        .unwrap();
    let names: Vec<String> = files
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["0001-one.patch", "0002-three.patch"]);
    let first = std::fs::read_to_string(&files[0]).unwrap();
    assert!(first.contains("Subject: [PATCH 1/2] one"), "{first}");

    // One commit is that commit, not everything since it.
    let single = repository.format_patches(&[&one]).unwrap();
    assert!(single.contains("Subject: [PATCH] one"), "{single}");
    assert!(!single.contains("three"), "{single}");

    // Config that adds a cover letter or base doesn't leak in.
    run(root, &["config", "format.coverLetter", "true"]);
    run(root, &["config", "format.useAutoBase", "true"]);
    let series = repository.format_patches(&[&three, &one]).unwrap();
    assert!(!series.contains("PATCH 0/2"), "{series}");

    // Not into a folder that already has files.
    let error = repository
        .save_patch_series(&[&three], &folder)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already has files"), "{error}");

    let series = repository.format_patches(&[&three, &one]).unwrap();
    assert!(series.find("[PATCH 1/2] one").unwrap() < series.find("[PATCH 2/2] three").unwrap());

    // Applied elsewhere, they become the same commits in order.
    let (other, applied) = repo("base\n");
    let result = applied.apply_patch_files(&files).unwrap();
    assert_eq!(result, bonsai_git::Integration::Completed);
    assert_eq!(
        run(other.path(), &["log", "--format=%s", "-3"])
            .lines()
            .collect::<Vec<_>>(),
        ["three", "one", "base"]
    );

    // Plain diffs and email patches don't mix.
    let plain = out.path().join("plain.diff");
    std::fs::write(&plain, "diff --git a/x b/x\n").unwrap();
    let error = applied
        .apply_patch_files(&[files[0].clone(), plain])
        .unwrap_err()
        .to_string();
    assert!(error.contains("Apply each kind"), "{error}");
}

#[test]
fn refuses_merges_in_a_patch_series() {
    let (dir, repository) = repo("base\n");
    let root = dir.path();
    run(root, &["checkout", "-qb", "side"]);
    std::fs::write(root.join("side.txt"), "side").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "side"]);
    run(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("main.txt"), "main").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "main"]);
    run(root, &["merge", "-q", "--no-edit", "side"]);
    let merge = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    let error = repository
        .format_patches(&[&merge, "HEAD~1"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("merge"), "{error}");
}

#[test]
fn applies_all_or_nothing() {
    let (dir, repository) = repo("one\ntwo\nthree\n");
    let root = dir.path();
    let out = tempfile::tempdir().unwrap();
    let good = out.path().join("1.diff");
    std::fs::write(
        &good,
        "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+new\n",
    )
    .unwrap();
    let bad = out.path().join("2.diff");
    std::fs::write(
        &bad,
        "diff --git a/file.txt b/file.txt\n--- a/file.txt\n+++ b/file.txt\n@@ -1 +1 @@\n-nope\n+changed\n",
    )
    .unwrap();
    assert!(repository.apply_patch_files(&[good.clone(), bad]).is_err());
    assert_eq!(
        run(root, &["status", "--porcelain"]),
        "",
        "nothing half-applied"
    );

    // A mail series where a later patch doesn't fit is taken back whole.
    std::fs::write(root.join("a.txt"), "a").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "add a"]);
    std::fs::write(root.join("a.txt"), "aa").unwrap();
    run(root, &["commit", "-qam", "change a"]);
    let first = out.path().join("0001.patch");
    let second = out.path().join("0002.patch");
    std::fs::write(
        &first,
        run(root, &["format-patch", "--stdout", "-1", "HEAD~1"]),
    )
    .unwrap();
    std::fs::write(&second, "From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\nFrom: A <a@b>\nSubject: [PATCH] empty\n\n---\n").unwrap();
    let (other, applied) = repo("one\ntwo\nthree\n");
    let head = run(other.path(), &["rev-parse", "HEAD"]);
    let error = applied
        .apply_patch_files(&[first, second])
        .unwrap_err()
        .to_string();
    assert!(error.contains("nothing changed"), "{error}");
    assert_eq!(run(other.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(applied.in_progress(), None);
}

#[test]
fn stages_some_lines_of_a_new_file() {
    let (dir, repository) = repo("base\n");
    let root = dir.path();
    std::fs::write(root.join("new.txt"), "one\ntwo\nthree\n").unwrap();
    let diff = patch(&repository, DiffTarget::Untracked("new.txt".into()));
    let partial = partial_patch(&diff, "new.txt", new(2), new(2), ApplyMode::Stage)
        .expect("a line is selected");
    repository.apply_patch(&partial, ApplyMode::Stage).unwrap();
    assert_eq!(run(root, &["show", ":new.txt"]), "two\n");
    // The rest stays in the file, unstaged.
    assert_eq!(
        std::fs::read_to_string(root.join("new.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
}
