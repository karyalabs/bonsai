//! Checking an annotated tag: who made it, when, its message, and whether
//! its signature holds up (`git verify-tag`).

use crate::{Error, Repository, Result, SignatureStatus};

/// What Check Tag shows about an annotated tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagCheck {
    pub name: String,
    /// `Name <email>`, when the tag records a tagger.
    pub tagger: Option<String>,
    pub tagger_email: Option<String>,
    /// Seconds since the Unix epoch.
    pub date: Option<i64>,
    /// The tag's message, without its signature.
    pub message: String,
    pub signature: TagSignature,
}

/// What `git verify-tag` made of a tag's signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagSignature {
    pub status: SignatureStatus,
    /// Who the key belongs to: an SSH allowed signer's principal, or the
    /// name GPG reports.
    pub signer: Option<String>,
    /// What the status means, and what to do about it, for people.
    pub explanation: String,
    /// What Git printed.
    pub output: String,
}

impl TagSignature {
    /// Reads `git verify-tag --raw` output: GPG's status lines, or
    /// ssh-keygen's messages. `succeeded` is its exit status.
    #[must_use]
    pub fn classify(output: &str, succeeded: bool) -> Self {
        let has = |needle: &str| output.contains(needle);
        let gpg_word = |status: &str| {
            output.lines().find_map(|line| {
                let rest = line.trim().strip_prefix("[GNUPG:] ")?;
                let rest = rest.strip_prefix(status)?.strip_prefix(' ')?;
                // `KEYID Name <email>`.
                rest.split_once(' ').map(|(_, who)| who.trim().to_owned())
            })
        };
        let (status, signer, explanation) = if has("no signature found") {
            (
                SignatureStatus::Unsigned,
                None,
                "This tag isn't signed, so nothing says who made it beyond the name it records."
                    .to_owned(),
            )
        } else if has("[GNUPG:] BADSIG") || has("incorrect signature") {
            (
                SignatureStatus::Bad,
                gpg_word("BADSIG"),
                "The signature doesn't match the tag: the tag changed after it was signed, or the signature is forged. Don't trust it."
                    .to_owned(),
            )
        } else if let Some(who) = ssh_signer(output) {
            (
                SignatureStatus::Good,
                Some(who.clone()),
                format!("Signed with a key that your allowed signers list trusts for {who}."),
            )
        } else if has("Good \"git\" signature") {
            (
                SignatureStatus::GoodUntrusted,
                None,
                "The signature is intact, but the key isn't in your allowed signers, so nothing says whose it is."
                    .to_owned(),
            )
        } else if has("allowedSignersFile needs to be configured") {
            (
                SignatureStatus::Unknown,
                None,
                "This tag has an SSH signature, but Git has no allowed signers list to check it against. Add a key in Settings, SSH Keys, or set gpg.ssh.allowedSignersFile."
                    .to_owned(),
            )
        } else if has("[GNUPG:] NO_PUBKEY") || has("[GNUPG:] ERRSIG") {
            (
                SignatureStatus::Unknown,
                None,
                "This tag has a GPG signature from a key that isn't in your keyring, so it can't be checked. Import the signer's public key, then check again."
                    .to_owned(),
            )
        } else if let Some(who) = gpg_word("EXPKEYSIG").or_else(|| gpg_word("REVKEYSIG")) {
            (
                SignatureStatus::GoodUntrusted,
                Some(who),
                if has("REVKEYSIG") {
                    "The signature is intact, but its key has been revoked."
                } else {
                    "The signature is intact, but its key has expired."
                }
                .to_owned(),
            )
        } else if let Some(who) = gpg_word("GOODSIG") {
            if has("[GNUPG:] TRUST_UNDEFINED") || has("[GNUPG:] TRUST_NEVER") {
                (
                    SignatureStatus::GoodUntrusted,
                    Some(who),
                    "The signature is intact, but you haven't said you trust its key, so nothing confirms whose it is."
                        .to_owned(),
                )
            } else {
                (
                    SignatureStatus::Good,
                    Some(who),
                    "Signed with a key you trust.".to_owned(),
                )
            }
        } else if succeeded {
            (
                SignatureStatus::Good,
                None,
                "Git says the signature is good.".to_owned(),
            )
        } else {
            (
                SignatureStatus::Unknown,
                None,
                "Git couldn't check the signature. Its message is below.".to_owned(),
            )
        };
        Self {
            status,
            signer,
            explanation,
            output: output.trim().to_owned(),
        }
    }
}

/// The principal in ssh-keygen's `Good "git" signature for <who> with …`.
fn ssh_signer(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("Good \"git\" signature for ")?;
        let end = rest.rfind(" with ")?;
        Some(rest[..end].to_owned())
    })
}

impl Repository {
    /// Reads annotated tag `name` and checks its signature.
    ///
    /// # Errors
    /// When the tag doesn't exist or isn't annotated.
    pub fn check_tag(&self, name: &str) -> Result<TagCheck> {
        let full = format!("refs/tags/{name}");
        let output = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(objecttype)%00%(taggername)%00%(taggeremail:trim)%00%(taggerdate:unix)%00%(contents:subject)%0a%0a%(contents:body)",
                    "--",
                    &full,
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let mut fields = text.splitn(5, '\0');
        let kind = fields.next().unwrap_or_default().trim();
        if kind.is_empty() {
            return Err(Error::Refused(format!("There's no tag named {name}.")));
        }
        if kind != "tag" {
            return Err(Error::Refused(format!(
                "{name} is a lightweight tag: it has no tagger, message or signature to check."
            )));
        }
        let some = |s: Option<&str>| {
            s.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let tagger_name = some(fields.next());
        let tagger_email = some(fields.next());
        let date = fields.next().and_then(|d| d.trim().parse().ok());
        let message = fields.next().unwrap_or_default().trim().to_owned();
        let tagger = match (&tagger_name, &tagger_email) {
            (Some(name), Some(email)) => Some(format!("{name} <{email}>")),
            (Some(name), None) => Some(name.clone()),
            (None, email) => email.clone(),
        };
        let verify = self.git().run_unchecked(
            &self
                .git()
                .command(["verify-tag", "--raw", "--", &full])
                .cwd(self.root()),
        )?;
        let printed = format!("{}\n{}", verify.record.stderr, verify.record.stdout);
        let mut signature = TagSignature::classify(&printed, verify.status.success());
        // A trusted key that belongs to someone other than the tagger: the
        // tag could have been made by anyone holding that key.
        if signature.status == SignatureStatus::Good
            && let (Some(signer), Some(email)) = (&signature.signer, &tagger_email)
            && !signer.to_lowercase().contains(&email.to_lowercase())
        {
            signature.status = SignatureStatus::GoodUntrusted;
            signature.explanation = format!(
                "The signature is intact, but its key belongs to {signer}, while the tag says it's from {email}."
            );
        }
        Ok(TagCheck {
            name: name.to_owned(),
            tagger,
            tagger_email,
            date,
            message,
            signature,
        })
    }
}
