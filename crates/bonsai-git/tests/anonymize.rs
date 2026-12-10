use std::path::Path;

use bonsai_git::{Git, Repository};

fn git(root: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada Lovelace",
        "-c",
        "user.email=ada@secret.example",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
        "-c",
        "init.defaultBranch=main",
    ];
    full.extend_from_slice(args);
    let git = Git::locate(None).unwrap();
    git.run(&git.command(full).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

#[test]
fn makes_a_copy_with_nothing_but_the_shape() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("payroll");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("salaries.csv"), "Ada,100000\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Add confidential salaries"]);
    git(&root, &["switch", "-qc", "raise-for-ada"]);
    std::fs::write(root.join("salaries.csv"), "Ada,120000\n").unwrap();
    git(&root, &["commit", "-qam", "Give Ada a raise"]);
    git(&root, &["switch", "-q", "main"]);
    std::fs::write(root.join("bonus.txt"), "secret bonus\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Plan the secret bonus"]);
    git(&root, &["merge", "-q", "--no-edit", "raise-for-ada"]);
    git(
        &root,
        &["tag", "-a", "v1-confidential", "-m", "Confidential release"],
    );
    std::fs::write(root.join("bonus.txt"), "stashed secret\n").unwrap();
    git(&root, &["stash", "-q"]);

    let repository = Repository::open(&Git::locate(None).unwrap(), &root).unwrap();
    let copy = dir.path().join("copy");
    repository.anonymized_copy(&copy, None).unwrap();

    // The same shape: 4 commits, one merge, two branches, one tag.
    let count = |root: &Path, args: &[&str]| git(root, args).lines().count();
    assert_eq!(count(&copy, &["rev-list", "--all"]), 4);
    assert_eq!(count(&copy, &["rev-list", "--all", "--merges"]), 1);
    assert_eq!(count(&copy, &["branch"]), 2);
    assert_eq!(count(&copy, &["tag"]), 1);
    // A branch is checked out, with nothing to commit.
    assert_eq!(git(&copy, &["status", "--porcelain"]), "");
    // Nothing of the original's words is left.
    let everything = [
        git(
            &copy,
            &["log", "--all", "-p", "--format=%an %ae %cn %ce %s %b"],
        ),
        git(&copy, &["for-each-ref"]),
        git(&copy, &["tag", "-n9"]),
    ]
    .join("\n");
    for word in [
        "Ada",
        "secret",
        "salaries",
        "bonus",
        "raise",
        "confidential",
        "Confidential",
        "main",
        "100000",
    ] {
        assert!(!everything.contains(word), "{word} leaked:\n{everything}");
    }

    // Nor anywhere in the copy's own files, such as reflogs or hooks.
    let mut stack = vec![copy.join(".git")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if !path.starts_with(copy.join(".git/objects")) {
                // Objects are compressed; Git read them out above.
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                for word in ["Ada", "secret"] {
                    assert!(!text.contains(word), "{word} leaked in {}", path.display());
                }
            }
        }
    }
    assert!(!copy.join(".git/logs").exists());

    // A detached HEAD leaves no stray ref.
    git(&root, &["switch", "-q", "--detach", "HEAD~1"]);
    let detached = dir.path().join("detached");
    repository.anonymized_copy(&detached, None).unwrap();
    let stray: Vec<_> = std::fs::read_dir(detached.join(".git"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("ref"))
        .collect();
    assert_eq!(stray, ["refs"]);

    // A folder with something in it is refused.
    assert!(repository.anonymized_copy(&root, None).is_err());
}
