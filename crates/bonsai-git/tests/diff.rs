use std::path::{Path, PathBuf};

use bonsai_git::{
    DiffAlgorithm, DiffOptions, DiffOutput, DiffTarget, Git, Oid, Repository, Whitespace,
};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Bonsai",
        "-c",
        "user.email=bonsai@example.com",
    ];
    full.extend_from_slice(args);
    git()
        .run(&git().command(full).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn patch(repository: &Repository, target: &DiffTarget) -> String {
    match repository.diff(target, DiffOptions::default()).unwrap() {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { bytes } => panic!("unexpectedly large: {bytes}"),
    }
}

fn fixture() -> (tempfile::TempDir, PathBuf, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("keep.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(
        root.join("old-name.txt"),
        "a long enough line to detect a rename\n".repeat(5),
    )
    .unwrap();
    std::fs::write(root.join("delete-me.txt"), "bye\n").unwrap();
    std::fs::write(root.join("no-newline.txt"), "end").unwrap();
    std::fs::write(root.join("image.bin"), [0_u8, 159, 146, 150, 0, 1, 2]).unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "first"]);
    (dir, root, repository)
}

#[test]
fn unstaged_and_staged_diffs_cover_renames_deletions_and_newlines() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("keep.txt"), "one\nzwei\nthree\n").unwrap();
    std::fs::write(root.join("no-newline.txt"), "end\n").unwrap();
    std::fs::remove_file(root.join("delete-me.txt")).unwrap();
    run(&root, &["mv", "old-name.txt", "new-name.txt"]);

    let unstaged = patch(&repository, &DiffTarget::Unstaged(Vec::new()));
    assert!(unstaged.contains("-two\n+zwei"), "{unstaged}");
    assert!(unstaged.contains("deleted file mode"), "{unstaged}");
    assert!(
        unstaged.contains("\\ No newline at end of file"),
        "{unstaged}"
    );

    let staged = patch(&repository, &DiffTarget::Staged(Vec::new()));
    assert!(staged.contains("rename from old-name.txt"), "{staged}");
    assert!(staged.contains("rename to new-name.txt"), "{staged}");

    let only_keep = patch(&repository, &DiffTarget::Unstaged(vec!["keep.txt".into()]));
    assert!(!only_keep.contains("delete-me.txt"));
}

#[test]
fn binary_and_unicode_changes() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("image.bin"), [0_u8, 1, 2, 3, 4, 5]).unwrap();
    std::fs::write(root.join("keep.txt"), "one\nдва 二 🌳\nthree\n").unwrap();
    let unstaged = patch(&repository, &DiffTarget::Unstaged(Vec::new()));
    assert!(unstaged.contains("GIT binary patch") || unstaged.contains("Binary files"));
    assert!(unstaged.contains("+два 二 🌳"), "{unstaged}");
}

#[test]
fn untracked_commit_and_range_diffs() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("fresh.txt"), "hello\n").unwrap();
    let untracked = patch(&repository, &DiffTarget::Untracked("fresh.txt".into()));
    assert!(untracked.contains("+++ b/fresh.txt"), "{untracked}");
    assert!(untracked.contains("+hello"));

    let first = Oid::new(run(&root, &["rev-parse", "HEAD"]).trim());
    let root_commit = patch(&repository, &DiffTarget::Commit(first.clone()));
    assert!(root_commit.contains("new file mode"), "{root_commit}");

    std::fs::write(root.join("keep.txt"), "uno\ntwo\nthree\n").unwrap();
    run(&root, &["commit", "-qam", "second"]);
    let second = Oid::new(run(&root, &["rev-parse", "HEAD"]).trim());
    let commit = patch(&repository, &DiffTarget::Commit(second.clone()));
    assert!(commit.contains("-one\n+uno"), "{commit}");
    assert!(!commit.contains("new file mode"));

    let range = patch(
        &repository,
        &DiffTarget::Range {
            from: first.clone(),
            to: second,
        },
    );
    assert_eq!(range, commit);

    // The work tree against an older commit, for one file.
    std::fs::write(root.join("keep.txt"), "uno\ndos\nthree\n").unwrap();
    let since = patch(
        &repository,
        &DiffTarget::WorkTreeSince {
            from: first,
            paths: vec![PathBuf::from("keep.txt")],
        },
    );
    assert!(since.contains("-one\n-two\n+uno\n+dos"), "{since}");
    assert_eq!(since.matches("diff --git").count(), 1);
}

#[test]
fn whitespace_modes_and_size_limit() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("keep.txt"), "one\ntwo  \nthree\n").unwrap();
    let show = patch(&repository, &DiffTarget::Unstaged(Vec::new()));
    assert!(show.contains("+two  "));
    let ignored = repository
        .diff(
            &DiffTarget::Unstaged(Vec::new()),
            DiffOptions {
                whitespace: Whitespace::IgnoreChanges,
                ..DiffOptions::default()
            },
        )
        .unwrap();
    assert_eq!(ignored, DiffOutput::Patch(String::new()));

    let limited = repository
        .diff(
            &DiffTarget::Unstaged(Vec::new()),
            DiffOptions {
                max_bytes: Some(10),
                ..DiffOptions::default()
            },
        )
        .unwrap();
    assert!(matches!(limited, DiffOutput::TooLarge { bytes } if bytes > 10));
}

#[test]
fn reads_a_file_as_each_version_has_it() {
    use bonsai_git::FileVersion;
    let dir = tempfile::tempdir().unwrap();
    let git = Git::locate(None).unwrap();
    let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
    let run = |args: &[&str]| {
        git.run(&git.command(args.iter().copied()).cwd(dir.path()))
            .unwrap()
    };
    run(&["config", "user.name", "Ada"]);
    run(&["config", "user.email", "ada@example.com"]);
    std::fs::write(dir.path().join("a.bin"), [0_u8, 1, 2]).unwrap();
    run(&["add", "."]);
    run(&["-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
    std::fs::write(dir.path().join("a.bin"), [0_u8, 9]).unwrap();
    run(&["add", "."]);
    std::fs::write(dir.path().join("a.bin"), [7_u8]).unwrap();
    let path = std::path::Path::new("a.bin");
    let read = |version: FileVersion| repository.file_version(path, &version).unwrap();
    assert_eq!(
        read(FileVersion::Commit("HEAD".into())),
        Some(vec![0, 1, 2])
    );
    assert_eq!(read(FileVersion::Index), Some(vec![0, 9]));
    assert_eq!(read(FileVersion::WorkTree), Some(vec![7]));
    assert_eq!(
        repository
            .file_version(std::path::Path::new("gone"), &FileVersion::Index)
            .unwrap(),
        None
    );
}

const FROBNITZ: &str = "#include <stdio.h>\n\n// Frobs foo heartily\nint frobnitz(int foo)\n{\n    int i;\n    for(i = 0; i < 10; i++)\n    {\n        printf(\"Your answer is: \");\n        printf(\"%d\\n\", foo);\n    }\n}\n\nint fact(int n)\n{\n    if(n > 1)\n    {\n        return fact(n-1) * n;\n    }\n    return 1;\n}\n\nint main(int argc, char **argv)\n{\n    frobnitz(fact(10));\n}\n";
const FIB: &str = "#include <stdio.h>\n\nint fib(int n)\n{\n    if(n > 2)\n    {\n        return fib(n-1) + fib(n-2);\n    }\n    return 1;\n}\n\n// Frobs foo heartily\nint frobnitz(int foo)\n{\n    int i;\n    for(i = 0; i < 10; i++)\n    {\n        printf(\"%d\\n\", foo);\n    }\n}\n\nint main(int argc, char **argv)\n{\n    frobnitz(fib(10));\n}\n";

#[test]
fn lines_up_with_the_chosen_algorithm_and_still_stages() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("frob.c"), FROBNITZ).unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "frob"]);
    std::fs::write(root.join("frob.c"), FIB).unwrap();
    let with = |algorithm| match repository
        .diff(
            &DiffTarget::Unstaged(Vec::new()),
            DiffOptions {
                algorithm,
                ..DiffOptions::default()
            },
        )
        .unwrap()
    {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { .. } => unreachable!(),
    };
    let myers = with(DiffAlgorithm::Default);
    let histogram = with(DiffAlgorithm::Histogram);
    // Myers pairs frobnitz's lines with fib's; histogram keeps frobnitz
    // whole and adds fib above it.
    assert!(myers.contains("-// Frobs foo heartily"));
    assert!(!histogram.contains("-// Frobs foo heartily"));
    assert!(histogram.contains("+int fib(int n)"));
    assert_eq!(histogram, with(DiffAlgorithm::Patience));
    assert_eq!(myers, with(DiffAlgorithm::Minimal));

    // `diff.algorithm` still decides the default.
    run(&root, &["config", "diff.algorithm", "histogram"]);
    assert_eq!(with(DiffAlgorithm::Default), histogram);
    assert_eq!(with(DiffAlgorithm::Minimal), myers, "a choice wins over it");

    // A histogram patch stages like any other.
    repository
        .apply_patch(&histogram, bonsai_git::ApplyMode::Stage)
        .unwrap();
    assert_eq!(run(&root, &["diff", "--name-only"]), "");
    assert_eq!(run(&root, &["diff", "--cached", "--name-only"]), "frob.c\n");
}

fn three_methods(changed: &str) -> String {
    use std::fmt::Write as _;
    let mut text = String::from("struct Counter;\n\nimpl Counter {\n");
    for name in ["first", "second", "third"] {
        let _ = writeln!(text, "    fn {name}(&self) -> u32 {{");
        for i in 0..8 {
            let _ = writeln!(text, "        let v{i} = {i};");
        }
        let value = if name == "second" { changed } else { "1" };
        let _ = write!(text, "        {value}\n    }}\n\n");
    }
    text.push_str("}\n");
    text
}

fn whole_functions(repository: &Repository) -> String {
    let options = DiffOptions {
        function_context: true,
        ..DiffOptions::default()
    };
    match repository
        .diff(&DiffTarget::Unstaged(Vec::new()), options)
        .unwrap()
    {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { bytes } => panic!("unexpectedly large: {bytes}"),
    }
}

#[test]
fn shows_the_whole_function_around_a_change() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("count.rs"), three_methods("1")).unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "count"]);
    std::fs::write(root.join("count.rs"), three_methods("2")).unwrap();

    let short = patch(&repository, &DiffTarget::Unstaged(Vec::new()));
    assert!(!short.contains(" fn second(&self)"), "{short}");

    // Indented methods only start a function with Rust's own pattern,
    // which Bonsai brings along; git alone would show the whole file.
    let whole = whole_functions(&repository);
    assert!(whole.contains(" fn second(&self)"), "{whole}");
    assert!(whole.contains("-        1\n+        2"), "{whole}");
    // Only that method's body, not its neighbours'.
    assert_eq!(whole.matches("let v0 = 0;").count(), 1, "{whole}");
}

#[test]
fn whole_functions_keep_the_users_own_attributes() {
    let (_dir, root, repository) = fixture();
    // The person says their .txt files are Rust; Bonsai's list comes
    // first, so theirs wins.
    let attributes = root.join("..").join("attributes");
    std::fs::write(&attributes, "*.txt diff=rust\n").unwrap();
    run(
        &root,
        &[
            "config",
            "core.attributesFile",
            attributes.to_str().unwrap(),
        ],
    );
    std::fs::write(root.join("count.txt"), three_methods("1")).unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "count"]);
    std::fs::write(root.join("count.txt"), three_methods("2")).unwrap();

    let whole = whole_functions(&repository);
    assert!(whole.contains(" fn second(&self)"), "{whole}");
    assert_eq!(whole.matches("let v0 = 0;").count(), 1, "{whole}");
}

#[test]
fn whole_functions_too_large_to_show_fall_back_to_a_few_lines() {
    let (_dir, root, repository) = fixture();
    // No function starts anywhere, so the whole file would show.
    let lines = |changed: &str| {
        use std::fmt::Write as _;
        let mut text = String::new();
        for i in 0..2000 {
            let _ = writeln!(text, "    line {i}");
        }
        text.push_str(changed);
        text
    };
    std::fs::write(root.join("big.json"), lines("    end\n")).unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "big"]);
    std::fs::write(root.join("big.json"), lines("    END\n")).unwrap();
    let options = DiffOptions {
        function_context: true,
        max_bytes: Some(4096),
        ..DiffOptions::default()
    };
    let DiffOutput::Patch(patch) = repository
        .diff(&DiffTarget::Unstaged(Vec::new()), options)
        .unwrap()
    else {
        panic!("expected the short patch");
    };
    assert!(patch.contains("+    END"), "{patch}");
    assert!(!patch.contains("line 10\n"), "{patch}");
}

#[test]
fn shows_how_a_merge_settled_its_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("f.txt"), "a\nb\nc\n").unwrap();
    std::fs::write(root.join("g.txt"), "x\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "base"]);
    run(&root, &["switch", "-qc", "topic"]);
    std::fs::write(root.join("f.txt"), "a\nT\nc\n").unwrap();
    run(&root, &["commit", "-qam", "topic"]);
    run(&root, &["switch", "-q", "main"]);
    std::fs::write(root.join("f.txt"), "a\nM\nc\n").unwrap();
    std::fs::write(root.join("g.txt"), "y\n").unwrap();
    run(&root, &["commit", "-qam", "main"]);
    git()
        .run_unchecked(
            &git()
                .command([
                    "-c",
                    "user.name=B",
                    "-c",
                    "user.email=b@e",
                    "merge",
                    "-q",
                    "topic",
                ])
                .cwd(&root),
        )
        .unwrap();
    std::fs::write(root.join("f.txt"), "a\nM+T\nc\n").unwrap();
    run(&root, &["commit", "-qam", "merged"]);
    let merge = Oid::new(run(&root, &["rev-parse", "HEAD"]).trim());

    let first_parent = patch(&repository, &DiffTarget::Commit(merge.clone()));
    assert!(first_parent.contains("+M+T"), "{first_parent}");
    assert!(!first_parent.contains("<<<<<<<"), "{first_parent}");

    if git().version() < bonsai_git::REMERGE_DIFF_SINCE {
        return;
    }
    let options = DiffOptions {
        remerge: true,
        ..DiffOptions::default()
    };
    let DiffOutput::Patch(resolved) = repository
        .diff(&DiffTarget::Commit(merge), options.clone())
        .unwrap()
    else {
        panic!("too large");
    };
    assert!(resolved.contains("-<<<<<<< "), "{resolved}");
    assert!(resolved.contains("+M+T"), "{resolved}");
    assert!(!resolved.contains("remerge CONFLICT"), "{resolved}");
    // g.txt merged cleanly, so it isn't in the resolution.
    assert!(!resolved.contains("g.txt"), "{resolved}");

    // A commit that isn't a merge shows its own changes, as ever.
    let parent = Oid::new(run(&root, &["rev-parse", "HEAD^1"]).trim());
    let DiffOutput::Patch(plain) = repository
        .diff(&DiffTarget::Commit(parent), options)
        .unwrap()
    else {
        panic!("too large");
    };
    assert!(plain.contains("+M"), "{plain}");
}

#[test]
fn hides_blank_line_changes_and_lines_matching_a_pattern() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("keep.txt"), "one\n\ntwo\nthree\n").unwrap();
    let hidden = |options: DiffOptions| match repository
        .diff(&DiffTarget::Unstaged(Vec::new()), options)
        .unwrap()
    {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { .. } => unreachable!(),
    };
    let blank = DiffOptions {
        ignore_blank_lines: true,
        ..DiffOptions::default()
    };
    assert!(blank.hides_changes());
    assert_eq!(hidden(blank), "");

    std::fs::write(root.join("keep.txt"), "one\ntwo\nthree\n").unwrap();
    // Git leaves out a change only when every line of it matches, so the
    // other change sits far enough away to be its own.
    let lines = (1..=20)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(root.join("long.txt"), format!("version = 1\n{lines}")).unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "long"]);
    std::fs::write(root.join("long.txt"), format!("version = 2\n{lines}four\n")).unwrap();
    let patch = hidden(DiffOptions {
        ignore_matching: Some("^version = [0-9]+$".into()),
        ..DiffOptions::default()
    });
    assert!(!patch.contains("version"), "{patch}");
    assert!(patch.contains("+four"), "{patch}");
}

#[test]
fn leaves_out_new_files_whose_every_change_is_hidden() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("blank.txt"), "\n\n").unwrap();
    run(&root, &["add", "-N", "blank.txt"]);
    let output = repository
        .diff(
            &DiffTarget::Unstaged(Vec::new()),
            DiffOptions {
                ignore_blank_lines: true,
                ..DiffOptions::default()
            },
        )
        .unwrap();
    assert_eq!(output, DiffOutput::Patch(String::new()));

    assert!(repository.check_ignore_pattern("^version").is_ok());
    let error = repository.check_ignore_pattern("foo(").unwrap_err();
    assert!(
        error.to_string().starts_with("Git can't read this pattern"),
        "{error}"
    );
}

#[test]
fn names_files_shown_through_a_text_converter_and_can_show_them_raw() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    std::fs::write(root.join(".gitattributes"), "*.bin diff=hexy\n").unwrap();
    std::fs::write(root.join("f.bin"), b"A\0\x01one\n").unwrap();
    std::fs::write(root.join("notes.txt"), "plain\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Add"]);
    std::fs::write(root.join("f.bin"), b"A\0\x01two\n").unwrap();
    let paths = [PathBuf::from("f.bin"), PathBuf::from("notes.txt")];

    // An attribute alone converts nothing.
    assert_eq!(repository.text_converters(&paths).unwrap(), []);
    run(root, &["config", "diff.hexy.textconv", "od -c"]);
    assert_eq!(
        repository.text_converters(&paths).unwrap(),
        [(PathBuf::from("f.bin"), "hexy".to_owned())]
    );

    let target = DiffTarget::Unstaged(vec![PathBuf::from("f.bin")]);
    assert!(patch(&repository, &target).contains("t   w   o"));
    let raw = match repository
        .diff(
            &target,
            DiffOptions {
                no_textconv: true,
                ..DiffOptions::default()
            },
        )
        .unwrap()
    {
        DiffOutput::Patch(patch) => patch,
        DiffOutput::TooLarge { .. } => unreachable!(),
    };
    assert!(raw.contains("GIT binary patch"), "{raw}");
}

#[test]
fn word_diffs_show_changed_words_in_a_rewrapped_paragraph() {
    let (_dir, root, repository) = fixture();
    std::fs::write(
        root.join("keep.txt"),
        "Bonsai is a git client for the Mac that\nmakes history easy to read.\n",
    )
    .unwrap();
    run(&root, &["commit", "-qam", "prose"]);
    std::fs::write(
        root.join("keep.txt"),
        "Bonsai is a native git client for macOS\nthat makes history easy to read.\n",
    )
    .unwrap();
    let options = DiffOptions {
        word_diff: true,
        ..DiffOptions::default()
    };
    let DiffOutput::Patch(text) = repository
        .diff(&DiffTarget::Unstaged(vec!["keep.txt".into()]), options)
        .unwrap()
    else {
        panic!("too large");
    };
    let files = bonsai_git::parse_word_diff(&text);
    assert_eq!(files.len(), 1);
    let lines = &files[0].hunks[0].lines;
    // "that" moved to the next line, unchanged: only the words that
    // changed are marked.
    let changed: Vec<String> = lines
        .iter()
        .flat_map(|l| &l.runs)
        .filter(|(kind, _)| *kind != bonsai_git::WordKind::Same)
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(changed, ["native", "the Mac", "macOS"]);
    assert!(!lines[1].changed());
}

#[test]
fn word_diffs_keep_accented_letters_and_dashes_whole() {
    let (_dir, root, repository) = fixture();
    std::fs::write(root.join("keep.txt"), "Le café — bien noté\n").unwrap();
    run(&root, &["commit", "-qam", "accents"]);
    std::fs::write(root.join("keep.txt"), "Le cafè — très noté\n").unwrap();
    let options = DiffOptions {
        word_diff: true,
        ..DiffOptions::default()
    };
    let DiffOutput::Patch(text) = repository
        .diff(&DiffTarget::Unstaged(vec!["keep.txt".into()]), options)
        .unwrap()
    else {
        panic!("too large");
    };
    assert!(!text.contains('\u{fffd}'), "{text}");
    let changed: Vec<String> = bonsai_git::parse_word_diff(&text)[0].hunks[0].lines[0]
        .runs
        .iter()
        .filter(|(kind, _)| *kind != bonsai_git::WordKind::Same)
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(changed, ["café", "cafè", "bien", "très"]);
}

/// Git takes its locale from the environment: none when the app starts
/// from the Dock, UTF-8 when it starts from a terminal.
#[test]
fn word_diffs_read_the_same_in_the_c_locale_and_a_utf8_one() {
    let utf8 = if cfg!(target_os = "macos") {
        "en_US.UTF-8"
    } else {
        "C.UTF-8"
    };
    for locale in ["C", utf8] {
        let (_dir, root, _) = fixture();
        let repository = Repository::open(&git().with_env("LC_ALL", locale), &root).unwrap();
        // "à" and "Å" end in bytes that are spaces in Latin-1.
        std::fs::write(
            root.join("keep.txt"),
            "Le café est à Århus, puis déjà_vu ici.\n",
        )
        .unwrap();
        run(&root, &["commit", "-qam", "accents"]);
        std::fs::write(
            root.join("keep.txt"),
            "Le cafè est à Åre, puis déjà_lu ici.\n",
        )
        .unwrap();
        let options = DiffOptions {
            word_diff: true,
            ..DiffOptions::default()
        };
        let DiffOutput::Patch(text) = repository
            .diff(&DiffTarget::Unstaged(vec!["keep.txt".into()]), options)
            .unwrap()
        else {
            panic!("too large");
        };
        assert!(!text.contains('\u{fffd}'), "{locale}: {text}");
        let changed: Vec<String> = bonsai_git::parse_word_diff(&text)[0].hunks[0].lines[0]
            .runs
            .iter()
            .filter(|(kind, _)| *kind != bonsai_git::WordKind::Same)
            .map(|(_, text)| text.clone())
            .collect();
        assert_eq!(
            changed,
            ["café", "cafè", "Århus", "Åre", "déjà_vu", "déjà_lu"],
            "{locale}"
        );
    }
}
