use std::path::Path;

use bonsai_git::{Git, Repository, SignatureStatus, TagSignature};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        // The test machine's own signing program may not check signatures.
        ("gpg.ssh.program", "ssh-keygen"),
    ] {
        run(dir.path(), &["config", key, value]);
    }
    run(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
    (dir, repository)
}

#[test]
fn reads_unsigned_and_lightweight_tags() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(
        root,
        &[
            "tag",
            "-a",
            "v1",
            "-m",
            "First\nstill the subject\n\nThe first one.",
        ],
    );
    run(root, &["tag", "light"]);
    run(root, &["tag", "-a", "outer", "v1", "-m", "A tag of a tag"]);
    let tree = run(root, &["rev-parse", "HEAD^{tree}"]);
    run(root, &["tag", "-a", "tree", tree.trim(), "-m", "A tree"]);
    let head = run(root, &["rev-parse", "HEAD"]);

    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.tagger.as_deref(), Some("Ada <ada@example.com>"));
    assert_eq!(check.tagger_email.as_deref(), Some("ada@example.com"));
    assert!(check.date.is_some());
    assert_eq!(check.message, "First\nstill the subject\n\nThe first one.");
    assert_eq!(check.signature.status, SignatureStatus::Unsigned);
    assert_eq!(
        check.commit.as_ref().map(bonsai_git::Oid::as_str),
        Some(head.trim())
    );
    assert_eq!(check.notes, Vec::<String>::new());

    // Through a tag of a tag to the commit; a tree has none.
    let outer = repository.check_tag("outer").unwrap();
    assert_eq!(
        outer.commit.as_ref().map(bonsai_git::Oid::as_str),
        Some(head.trim())
    );
    assert_eq!(repository.check_tag("tree").unwrap().commit, None);

    // A tag object stored under another name says so.
    let object = run(root, &["rev-parse", "v1"]);
    run(root, &["update-ref", "refs/tags/v9", object.trim()]);
    let moved = repository.check_tag("v9").unwrap();
    assert!(
        moved.notes.iter().any(|n| n.contains("made as v1")),
        "{moved:?}"
    );

    assert!(repository.check_tag("light").is_err());
    assert!(repository.check_tag("missing").is_err());
}

#[test]
fn checks_ssh_signatures_against_allowed_signers() {
    let (dir, repository) = repo();
    let root = dir.path();
    let key = root.join(".git/test-key");
    let made = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(&key)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("ssh-keygen isn't available; skipping");
        return;
    }
    let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    run(root, &["config", "gpg.format", "ssh"]);
    run(root, &["config", "user.signingkey", key.to_str().unwrap()]);
    run(root, &["tag", "-s", "v1", "-m", "Signed"]);

    // No allowed signers list.
    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::Unknown);
    assert!(check.signature.explanation.contains("allowed signers"));

    // Trusted for the tagger.
    let signers = root.join(".git/allowed_signers");
    run(
        root,
        &[
            "config",
            "gpg.ssh.allowedSignersFile",
            signers.to_str().unwrap(),
        ],
    );
    std::fs::write(&signers, format!("ada@example.com {public}")).unwrap();
    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::Good, "{check:?}");
    assert_eq!(check.signature.signer.as_deref(), Some("ada@example.com"));
    assert_eq!(check.notes, Vec::<String>::new());

    // Trusted for a pattern that fits the tagger.
    std::fs::write(&signers, format!("*@example.com {public}")).unwrap();
    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::Good);
    assert_eq!(check.notes, Vec::<String>::new(), "{check:?}");

    // Trusted, but for someone else.
    std::fs::write(&signers, format!("bob@example.com {public}")).unwrap();
    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::Good);
    assert!(check.notes.iter().any(|n| n.contains("bob@example.com")));

    // Not in the list.
    std::fs::write(&signers, "").unwrap();
    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::GoodUntrusted);

    // Changed after signing.
    std::fs::write(&signers, format!("ada@example.com {public}")).unwrap();
    let raw = run(root, &["cat-file", "tag", "v1"]).replace("Signed", "Signee");
    let forged = git()
        .run(
            &git()
                .command(["hash-object", "-t", "tag", "-w", "--stdin"])
                .stdin(raw.into_bytes())
                .cwd(root),
        )
        .unwrap()
        .stdout_lossy();
    run(root, &["update-ref", "refs/tags/forged", forged.trim()]);
    let check = repository.check_tag("forged").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::Bad);
}

#[test]
fn classifies_gpg_status_lines() {
    let good = "[GNUPG:] GOODSIG ABCD Ada <ada@example.com>\n[GNUPG:] TRUST_ULTIMATE 0 pgp";
    let check = TagSignature::classify(good, true);
    assert_eq!(check.status, SignatureStatus::Good);
    assert_eq!(check.signer.as_deref(), Some("Ada <ada@example.com>"));
    let untrusted = "[GNUPG:] GOODSIG ABCD Ada <ada@example.com>\n[GNUPG:] TRUST_UNDEFINED 0 pgp";
    assert_eq!(
        TagSignature::classify(untrusted, true).status,
        SignatureStatus::GoodUntrusted
    );
    assert_eq!(
        TagSignature::classify("[GNUPG:] EXPKEYSIG ABCD Ada", true).status,
        SignatureStatus::GoodUntrusted
    );
    assert_eq!(
        TagSignature::classify("[GNUPG:] BADSIG ABCD Ada", false).status,
        SignatureStatus::Bad
    );
    let missing = TagSignature::classify(
        "[GNUPG:] ERRSIG ABCD 1 8 00 0 9\n[GNUPG:] NO_PUBKEY ABCD",
        false,
    );
    assert_eq!(missing.status, SignatureStatus::Unknown);
    assert!(missing.explanation.contains("keyring"));
    let unsupported = TagSignature::classify("[GNUPG:] ERRSIG ABCD 99 8 00 0 4", false);
    assert_eq!(unsupported.status, SignatureStatus::Unknown);
    assert!(!unsupported.explanation.contains("keyring"));
    // gpg.minTrustLevel refused it.
    let low = "[GNUPG:] GOODSIG ABCD Ada <ada@example.com>\n[GNUPG:] TRUST_MARGINAL 0 pgp";
    assert_eq!(
        TagSignature::classify(low, false).status,
        SignatureStatus::GoodUntrusted
    );
    assert_eq!(
        TagSignature::classify("[GNUPG:] EXPSIG ABCD Ada", true).status,
        SignatureStatus::GoodUntrusted
    );
}
