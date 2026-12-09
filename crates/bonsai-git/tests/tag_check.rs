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
    run(root, &["tag", "-a", "v1", "-m", "First\n\nThe first one."]);
    run(root, &["tag", "light"]);

    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.tagger.as_deref(), Some("Ada <ada@example.com>"));
    assert_eq!(check.tagger_email.as_deref(), Some("ada@example.com"));
    assert!(check.date.is_some());
    assert_eq!(check.message, "First\n\nThe first one.");
    assert_eq!(check.signature.status, SignatureStatus::Unsigned);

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

    // Trusted, but for someone else.
    std::fs::write(&signers, format!("bob@example.com {public}")).unwrap();
    let check = repository.check_tag("v1").unwrap();
    assert_eq!(check.signature.status, SignatureStatus::GoodUntrusted);
    assert!(check.signature.explanation.contains("bob@example.com"));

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
    assert_eq!(
        TagSignature::classify(
            "[GNUPG:] ERRSIG ABCD 1 8 00 0 9\n[GNUPG:] NO_PUBKEY ABCD",
            false
        )
        .status,
        SignatureStatus::Unknown
    );
}
