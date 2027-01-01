use std::{cell::RefCell, path::Path};

use bonsai_git::{AuthorStep, Git, Identity, PurgeBlocker, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    let mut full = vec!["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"];
    full.extend_from_slice(args);
    git()
        .run(&git().command(full).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn commit_as(root: &Path, who: (&str, &str), committer: (&str, &str), file: &str, message: &str) {
    std::fs::write(root.join(file), message).unwrap();
    run(root, &["add", "--all"]);
    let author = format!("{} <{}>", who.0, who.1);
    let name = format!("user.name={}", committer.0);
    let email = format!("user.email={}", committer.1);
    run(
        root,
        &[
            "-c", &name, "-c", &email, "commit", "-qm", message, "--author", &author,
        ],
    );
}

const WORK: (&str, &str) = ("Ada Work", "ada@corp.example");
const HOME: (&str, &str) = ("Ada", "ada@home.example");
const BOB: (&str, &str) = ("Bob", "bob@example.com");

/// main: three commits, one by Bob; a feature branch with a commit Bob
/// authored and Ada (work) committed; an annotated tag Ada (work) made; a
/// stash.
fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", WORK.0]);
    run(root, &["config", "user.email", WORK.1]);
    commit_as(root, WORK, WORK, "a.txt", "first");
    commit_as(root, BOB, BOB, "b.txt", "bob's work");
    run(root, &["tag", "-a", "v1", "-m", "v1"]);
    run(root, &["switch", "-qc", "feature"]);
    commit_as(root, BOB, WORK, "c.txt", "picked by Ada");
    run(root, &["switch", "-q", "main"]);
    commit_as(
        root,
        WORK,
        WORK,
        "a.txt",
        "second by Ada Work <ada@corp.example>",
    );
    std::fs::write(root.join("a.txt"), "stashed").unwrap();
    run(root, &["stash", "-q"]);
    (dir, repository)
}

fn people(root: &Path, revision: &str) -> Vec<String> {
    run(root, &["log", revision, "--format=%an <%ae>|%cn <%ce>"])
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn lists_identities_by_commits() {
    let (_dir, repository) = repo();
    let found: Vec<(String, usize)> = repository
        .history_identities()
        .unwrap()
        .into_iter()
        .map(|i| (i.identity.to_string(), i.commits))
        .collect();
    assert_eq!(
        found,
        [
            ("Ada Work <ada@corp.example>".to_owned(), 3),
            ("Bob <bob@example.com>".to_owned(), 2),
        ]
    );
    assert_eq!(
        repository.current_identity().unwrap(),
        Some(Identity::new(WORK.0, WORK.1))
    );
}

#[test]
fn scans_rewrites_and_restores() {
    let (dir, repository) = repo();
    let root = dir.path();
    let work = Identity::new(WORK.0, WORK.1);
    let home = Identity::new(HOME.0, HOME.1);
    let before_main = run(root, &["rev-parse", "main"]);
    let bob_commit = run(root, &["rev-parse", "main~1"]);

    let scan = repository
        .author_rewrite_scan(std::slice::from_ref(&work))
        .unwrap();
    assert_eq!(scan.blockers, []);
    assert_eq!((scan.commits, scan.tags), (3, 1));
    assert_eq!(
        scan.refs,
        ["refs/heads/feature", "refs/heads/main", "refs/tags/v1"]
    );

    let backups = tempfile::tempdir().unwrap();
    let steps = RefCell::new(Vec::new());
    let report = repository
        .rewrite_authors(&[work], &home, backups.path(), &|s| {
            steps.borrow_mut().push(s);
        })
        .unwrap();
    assert_eq!(
        *steps.borrow(),
        [AuthorStep::Backup, AuthorStep::Rewrite, AuthorStep::Cleanup]
    );
    assert!(report.backup.exists());
    // Bob's commit on main gets a new ID too, since its parent changed.
    assert_eq!(report.commits_rewritten, 4);
    // Two commits as author and committer, one as committer, one tag.
    assert_eq!(report.lines_changed, 2 * 2 + 1 + 1);

    assert_eq!(
        people(root, "main"),
        [
            "Ada <ada@home.example>|Ada <ada@home.example>",
            "Bob <bob@example.com>|Bob <bob@example.com>",
            "Ada <ada@home.example>|Ada <ada@home.example>",
        ]
    );
    assert_eq!(
        people(root, "feature")[0],
        "Bob <bob@example.com>|Ada <ada@home.example>"
    );
    assert_eq!(
        run(
            root,
            &[
                "for-each-ref",
                "--format=%(taggername) %(taggeremail)",
                "refs/tags/v1"
            ]
        )
        .trim(),
        "Ada <ada@home.example>"
    );
    // Messages and dates stay; Bob's own commit gets a new ID only because
    // its parent changed.
    assert_eq!(
        run(root, &["log", "-1", "--format=%s", "main"]).trim(),
        "second by Ada Work <ada@corp.example>"
    );
    assert_ne!(run(root, &["rev-parse", "main~1"]), bob_commit);
    // The stash is kept and the work tree is clean.
    assert_eq!(run(root, &["stash", "list"]).lines().count(), 1);
    assert_eq!(run(root, &["status", "--porcelain"]).trim(), "");

    repository.restore_backup(&report.backup).unwrap();
    assert_eq!(run(root, &["rev-parse", "main"]), before_main);
}

#[test]
fn refuses_with_changes_or_without_matches() {
    let (dir, repository) = repo();
    let root = dir.path();
    let home = Identity::new(HOME.0, HOME.1);
    let backups = tempfile::tempdir().unwrap();
    assert!(
        repository
            .rewrite_authors(
                std::slice::from_ref(&home),
                &Identity::new("X", "x@example.com"),
                backups.path(),
                &|_| {}
            )
            .is_err()
    );
    std::fs::write(root.join("a.txt"), "dirty").unwrap();
    let scan = repository
        .author_rewrite_scan(&[Identity::new(WORK.0, WORK.1)])
        .unwrap();
    assert_eq!(scan.blockers, [PurgeBlocker::UncommittedChanges]);
    assert!(
        repository
            .rewrite_authors(
                &[Identity::new(WORK.0, WORK.1)],
                &home,
                backups.path(),
                &|_| {}
            )
            .is_err()
    );
    assert_eq!(std::fs::read_dir(backups.path()).unwrap().count(), 0);
}

#[test]
fn history_before_the_first_change_keeps_its_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", WORK.0]);
    run(root, &["config", "user.email", WORK.1]);
    commit_as(root, BOB, BOB, "a.txt", "bob first");
    run(root, &["branch", "untouched"]);
    // A tag Ada (work) made on Bob's commit: the tag changes, the commit
    // doesn't.
    run(root, &["tag", "-a", "v0", "-m", "v0"]);
    commit_as(root, WORK, WORK, "b.txt", "ada second");
    let bob = run(root, &["rev-parse", "untouched"]);
    let ada = run(root, &["rev-parse", "main"]);
    let tag = run(root, &["rev-parse", "v0"]);

    let backups = tempfile::tempdir().unwrap();
    let report = repository
        .rewrite_authors(
            &[Identity::new(WORK.0, WORK.1)],
            &Identity::new(HOME.0, HOME.1),
            backups.path(),
            &|_| {},
        )
        .unwrap();

    assert_eq!(report.commits_rewritten, 1);
    assert_eq!(run(root, &["rev-parse", "untouched"]), bob);
    assert_eq!(run(root, &["rev-parse", "main~1"]), bob);
    assert_ne!(run(root, &["rev-parse", "main"]), ada);
    assert_ne!(run(root, &["rev-parse", "v0"]), tag);
    assert_eq!(run(root, &["rev-parse", "v0^{commit}"]), bob);
    assert_eq!(
        run(
            root,
            &["for-each-ref", "--format=%(taggeremail)", "refs/tags/v0"]
        )
        .trim(),
        "<ada@home.example>"
    );
    let changed: Vec<&str> = report.refs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(changed, ["refs/heads/main", "refs/tags/v0"]);
}

fn rewrite(repository: &Repository, from: &[Identity], to: &Identity) -> bonsai_git::AuthorReport {
    let backups = tempfile::tempdir().unwrap();
    repository
        .rewrite_authors(from, to, backups.path(), &|_| {})
        .unwrap()
}

fn plain_repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    run(dir.path(), &["config", "user.name", WORK.0]);
    run(dir.path(), &["config", "user.email", WORK.1]);
    (dir, repository)
}

#[test]
fn lists_tagger_only_identities() {
    let (dir, repository) = plain_repo();
    let root = dir.path();
    commit_as(root, BOB, BOB, "a.txt", "bob");
    run(
        root,
        &[
            "-c",
            "user.name=Tess",
            "-c",
            "user.email=tess@example.com",
            "tag",
            "-a",
            "v1",
            "-m",
            "v1",
        ],
    );
    let found = repository.history_identities().unwrap();
    let tess = found
        .iter()
        .find(|i| i.identity == Identity::new("Tess", "tess@example.com"))
        .expect("the tagger is listed");
    assert_eq!((tess.commits, tess.tags), (0, 1));
}

#[test]
fn changes_only_the_case_of_an_email() {
    let (dir, repository) = plain_repo();
    let root = dir.path();
    let shouty = ("Ada", "ADA@home.example");
    commit_as(root, shouty, shouty, "a.txt", "one");
    commit_as(root, HOME, HOME, "a.txt", "two");
    let report = rewrite(
        &repository,
        &[Identity::new(shouty.0, shouty.1)],
        &Identity::new(HOME.0, HOME.1),
    );
    assert_eq!(
        report.lines_changed, 2,
        "only the upper-case commit changes"
    );
    assert_eq!(
        people(root, "main"),
        [
            "Ada <ada@home.example>|Ada <ada@home.example>",
            "Ada <ada@home.example>|Ada <ada@home.example>",
        ]
    );
}

#[test]
fn rewrites_commits_in_another_encoding() {
    let (dir, repository) = plain_repo();
    let root = dir.path();
    // A Latin-1 commit by José, then one by Ada (work) on top of it.
    let latin1_name = b"Jos\xe9";
    let latin1_message = b"caf\xe9\n";
    std::fs::write(root.join("a.txt"), "one").unwrap();
    std::fs::write(root.join("msg"), latin1_message).unwrap();
    run(root, &["add", "a.txt"]);
    let output = git()
        .run(
            &git()
                .command([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "i18n.commitEncoding=ISO-8859-1",
                    "commit",
                    "-q",
                    "-F",
                    "msg",
                ])
                .cwd(root)
                .env(
                    "GIT_AUTHOR_NAME",
                    <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(latin1_name),
                )
                .env("GIT_AUTHOR_EMAIL", "jose@example.com"),
        )
        .map(drop);
    output.unwrap();
    std::fs::remove_file(root.join("msg")).unwrap();
    commit_as(root, WORK, WORK, "a.txt", "two");
    let jose = Identity::new("Jos\u{e9}", "jose@example.com");
    assert!(
        repository
            .history_identities()
            .unwrap()
            .iter()
            .any(|i| i.identity == jose),
        "names are read in UTF-8"
    );

    // Changing José's own commit, which is in Latin-1.
    rewrite(
        &repository,
        &[jose],
        &Identity::new("José", "jose@home.example"),
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%an <%ae>|%s", "main~1"]).trim(),
        "José <jose@home.example>|café"
    );
}

#[test]
fn rewrites_a_tag_of_a_tag() {
    let (dir, repository) = plain_repo();
    let root = dir.path();
    commit_as(root, WORK, WORK, "a.txt", "one");
    run(
        root,
        &[
            "-c",
            "user.name=Bob",
            "-c",
            "user.email=bob@example.com",
            "tag",
            "-a",
            "inner",
            "-m",
            "inner",
        ],
    );
    run(
        root,
        &[
            "-c",
            "user.name=Bob",
            "-c",
            "user.email=bob@example.com",
            "tag",
            "-a",
            "outer",
            "-m",
            "outer",
            "inner",
        ],
    );
    let scan = repository
        .author_rewrite_scan(&[Identity::new(WORK.0, WORK.1)])
        .unwrap();
    assert!(scan.refs.contains(&"refs/tags/outer".to_owned()));
    rewrite(
        &repository,
        &[Identity::new(WORK.0, WORK.1)],
        &Identity::new(HOME.0, HOME.1),
    );
    assert_eq!(
        run(root, &["rev-parse", "outer^{commit}"]),
        run(root, &["rev-parse", "main"])
    );
}

#[test]
fn refuses_a_shallow_clone_or_a_detached_head_off_every_branch() {
    let (origin, _) = plain_repo();
    commit_as(origin.path(), WORK, WORK, "a.txt", "one");
    commit_as(origin.path(), WORK, WORK, "a.txt", "two");
    let clones = tempfile::tempdir().unwrap();
    let url = format!("file://{}", origin.path().display());
    run(
        clones.path(),
        &["clone", "-q", "--depth", "1", &url, "shallow"],
    );
    let shallow = Repository::open(&git(), &clones.path().join("shallow")).unwrap();
    let work = [Identity::new(WORK.0, WORK.1)];
    assert!(
        shallow
            .author_rewrite_scan(&work)
            .unwrap()
            .blockers
            .contains(&PurgeBlocker::Shallow)
    );

    let (dir, repository) = plain_repo();
    let root = dir.path();
    commit_as(root, WORK, WORK, "a.txt", "one");
    run(root, &["switch", "-q", "--detach"]);
    commit_as(root, WORK, WORK, "a.txt", "loose");
    assert_eq!(
        repository.author_rewrite_scan(&work).unwrap().blockers,
        [PurgeBlocker::DetachedOffBranch]
    );
}

/// Notes are kept by commit hash, and the rewrite gives commits new ones,
/// so each note is copied to the commit that replaced its own. The notes
/// commits get the new identity too.
#[test]
fn notes_stay_on_their_commits_after_the_rewrite() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["notes", "add", "-m", "Reviewed by Grace", "main"]);
    run(root, &["notes", "add", "-m", "Bob's first", "main~1"]);
    let notes = "second by Ada Work <ada@corp.example>: Reviewed by Grace\n\nbob's work: Bob's first\n\nfirst: \n";
    assert_eq!(run(root, &["log", "--format=%s: %N", "main"]), notes);

    let work = Identity::new(WORK.0, WORK.1);
    let home = Identity::new(HOME.0, HOME.1);
    rewrite(&repository, &[work], &home);

    assert_eq!(run(root, &["log", "--format=%s: %N", "main"]), notes);
    assert_eq!(
        run(
            root,
            &["log", "--format=%an <%ae>|%cn <%ce>", "refs/notes/commits"]
        )
        .lines()
        .filter(|who| *who != "Ada <ada@home.example>|Ada <ada@home.example>")
        .count(),
        0
    );
}
