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
    /// The commit the tag leads to, through any tags of tags; `None` when
    /// it tags a tree or a blob.
    pub commit: Option<crate::Oid>,
    /// Things worth a second look, such as a key trusted for someone other
    /// than the tagger, for people.
    pub notes: Vec<String>,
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
        Self::classify_for(output, succeeded, "tag")
    }

    /// Like [`Self::classify`], for `git verify-commit --raw` or
    /// `verify-tag` output: `object` is `commit` or `tag`, for the words.
    #[must_use]
    pub fn classify_for(output: &str, succeeded: bool, object: &str) -> Self {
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
                format!(
                    "This {object} isn't signed, so nothing says who made it beyond the name it records."
                ),
            )
        } else if has("[GNUPG:] BADSIG") || has("incorrect signature") {
            (
                SignatureStatus::Bad,
                gpg_word("BADSIG"),
                format!(
                    "The signature doesn't match the {object}: the {object} changed after it was signed, or the signature is forged. Don't trust it."
                ),
            )
        } else if has("Unable to open allowed keys file") {
            (
                SignatureStatus::Unknown,
                None,
                "Git's allowed signers file (gpg.ssh.allowedSignersFile) is missing, so SSH signatures can't be checked. Add a key in Settings, SSH Keys, or fix the setting."
                    .to_owned(),
            )
        } else if has("key has expired") || has("Key has expired") {
            (
                SignatureStatus::GoodUntrusted,
                ssh_signer(output),
                format!(
                    "The signature is intact, but the allowed signers list says its key was no longer valid when the {object} was made."
                ),
            )
        } else if let Some(who) = ssh_signer(output).filter(|_| succeeded) {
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
                format!(
                    "This {object} has an SSH signature, but Git has no allowed signers list to check it against. Add a key in Settings, SSH Keys, or set gpg.ssh.allowedSignersFile."
                ),
            )
        } else if has("[GNUPG:] NO_PUBKEY") || gpg_error(output) == Some("9") {
            (
                SignatureStatus::Unknown,
                None,
                format!(
                    "This {object} has a GPG signature from a key that isn't in your keyring, so it can't be checked. Import the signer's public key, then check again."
                ),
            )
        } else if has("[GNUPG:] ERRSIG") {
            (
                SignatureStatus::Unknown,
                None,
                "GPG couldn't check this signature, for instance because it uses an algorithm it doesn't support. Its message is below."
                    .to_owned(),
            )
        } else if let Some(who) = gpg_word("EXPSIG") {
            (
                SignatureStatus::GoodUntrusted,
                Some(who),
                "The signature is intact, but the signature itself has expired.".to_owned(),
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
            if !succeeded {
                (
                    SignatureStatus::GoodUntrusted,
                    Some(who),
                    "The signature is intact, but Git's trust settings (gpg.minTrustLevel) don't accept its key."
                        .to_owned(),
                )
            } else if has("[GNUPG:] TRUST_UNDEFINED") || has("[GNUPG:] TRUST_NEVER") {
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

/// The reason code in GPG's `ERRSIG keyid algo hash class time rc` line.
fn gpg_error(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("[GNUPG:] ERRSIG ")?;
        rest.split_whitespace().nth(5)
    })
}

/// Whether `email` fits an allowed signers principal: a comma-separated
/// list of patterns where `*` and `?` match any text or character.
fn principal_fits(principals: &str, email: &str) -> bool {
    fn fits(pattern: &[u8], text: &[u8]) -> bool {
        match (pattern.first(), text.first()) {
            (None, None) => true,
            (Some(b'*'), _) => {
                fits(&pattern[1..], text) || (!text.is_empty() && fits(pattern, &text[1..]))
            }
            (Some(b'?'), Some(_)) => fits(&pattern[1..], &text[1..]),
            (Some(p), Some(t)) if p.eq_ignore_ascii_case(t) => fits(&pattern[1..], &text[1..]),
            _ => false,
        }
    }
    principals.split(',').any(|p| {
        let p = p.trim();
        // A negated pattern only narrows a list; it never vouches.
        !p.starts_with('!') && fits(p.as_bytes(), email.as_bytes())
    })
}

/// What Check Signature shows about a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSignatureCheck {
    pub signature: TagSignature,
    /// The committer, `Name <email>`: who the signature should be from.
    pub committer: String,
    /// Things worth a second look, such as a key trusted for someone other
    /// than the committer.
    pub notes: Vec<String>,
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
                    "--format=%(objecttype)%00%(tag)%00%(taggername)%00%(taggeremail:trim)%00%(taggerdate:unix)%00%(contents:signature)%00%(contents)",
                    "--",
                    &full,
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let mut fields = text.splitn(7, '\0');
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
        let made_as = some(fields.next());
        let tagger_name = some(fields.next());
        let tagger_email = some(fields.next());
        let date = fields.next().and_then(|d| d.trim().parse().ok());
        let signature_block = fields.next().unwrap_or_default().to_owned();
        let contents = fields.next().unwrap_or_default().trim_end_matches('\n');
        let contents = contents
            .strip_suffix(signature_block.trim_end_matches('\n'))
            .unwrap_or(contents);
        // Git before 2.34 doesn't know SSH signatures, so leaves them in.
        let old_ssh = contents.find("-----BEGIN SSH SIGNATURE-----");
        let message = old_ssh
            .map_or(contents, |at| &contents[..at])
            .trim()
            .to_owned();
        let tagger = match (&tagger_name, &tagger_email) {
            (Some(name), Some(email)) => Some(format!("{name} <{email}>")),
            (Some(name), None) => Some(name.clone()),
            (None, email) => email.clone(),
        };
        // Git's messages are matched in English.
        let verify = self.git().run_unchecked(
            &self
                .git()
                .command(["verify-tag", "--raw", "--", &full])
                .env("LC_ALL", "C")
                .env("LANGUAGE", "C")
                .cwd(self.root()),
        )?;
        let printed = format!("{}\n{}", verify.record.stderr, verify.record.stdout);
        let mut signature = TagSignature::classify(&printed, verify.status.success());
        if old_ssh.is_some() && signature.status == SignatureStatus::Unsigned {
            signature.status = SignatureStatus::Unknown;
            "This tag has an SSH signature, which needs Git 2.34 or later to check."
                .clone_into(&mut signature.explanation);
        }
        let mut notes = Vec::new();
        // An allowed signers principal that doesn't fit the tagger: the tag
        // could have been made by anyone holding that key. GPG keys can
        // carry several identities, and only the main one is reported, so
        // they aren't compared.
        if signature.status == SignatureStatus::Good
            && ssh_signer(&printed).is_some()
            && let (Some(signer), Some(email)) = (&signature.signer, &tagger_email)
            && !principal_fits(signer, email)
        {
            notes.push(format!(
                "The key is trusted for {signer}, but the tag says it's from {email}."
            ));
        }
        if let Some(made_as) = made_as.filter(|made| made != name) {
            notes.push(format!(
                "This tag was made as {made_as} and stored here as {name}, so its signature vouches for {made_as}."
            ));
        }
        let commit = self.git().run_unchecked(
            &self
                .git()
                .command(["rev-parse", "--verify", "-q", &format!("{full}^{{commit}}")])
                .cwd(self.root()),
        )?;
        let commit = commit
            .status
            .success()
            .then(|| crate::Oid::new(commit.record.stdout.trim()));
        Ok(TagCheck {
            name: name.to_owned(),
            tagger,
            tagger_email,
            date,
            message,
            signature,
            commit,
            notes,
        })
    }

    /// Checks commit `oid`'s signature with `git verify-commit`, which runs
    /// GPG or ssh-keygen: one commit at a time, on request.
    ///
    /// # Errors
    /// When the commit can't be read.
    pub fn check_commit_signature(&self, oid: &crate::Oid) -> Result<CommitSignatureCheck> {
        let committer = self.git().run(
            &self
                .git()
                .command([
                    "show",
                    "-s",
                    "--format=%cN%x00%cE",
                    "--end-of-options",
                    oid.as_str(),
                    "--",
                ])
                .cwd(self.root()),
        )?;
        let committer = committer.stdout_lossy();
        let mut fields = committer.trim_end().splitn(2, '\0');
        let name = fields.next().unwrap_or_default().to_owned();
        let email = fields.next().unwrap_or_default().to_owned();
        let committer = if email.is_empty() {
            name
        } else {
            format!("{name} <{email}>")
        };
        // `verify-commit` says nothing at all about an unsigned commit, and
        // `%G?` says N for an SSH signature it can't check: read the header.
        let signed = self.has_signature_header(oid)?;
        if !signed {
            return Ok(CommitSignatureCheck {
                signature: TagSignature::classify_for("no signature found", false, "commit"),
                committer,
                notes: Vec::new(),
            });
        }
        let verify = self.git().run_unchecked(
            &self
                .git()
                .command(["verify-commit", "--raw", "--end-of-options", oid.as_str()])
                .env("LC_ALL", "C")
                .env("LANGUAGE", "C")
                .cwd(self.root()),
        )?;
        let printed = format!("{}\n{}", verify.record.stderr, verify.record.stdout);
        let signature = TagSignature::classify_for(&printed, verify.status.success(), "commit");
        let mut notes = Vec::new();
        // A key vouched for someone other than the committer: the commit
        // could have been made by anyone holding that key.
        if signature.status == SignatureStatus::Good
            && !email.is_empty()
            && let Some(signer) = &signature.signer
        {
            let fits = if ssh_signer(&printed).is_some() {
                principal_fits(signer, &email)
            } else {
                // GPG names the key's main identity, `Name <email>`.
                signer
                    .rsplit_once('<')
                    .and_then(|(_, rest)| rest.split_once('>'))
                    .is_none_or(|(address, _)| address.eq_ignore_ascii_case(&email))
            };
            if !fits {
                notes.push(format!(
                    "The key is trusted for {signer}, but the committer is {email}."
                ));
            }
        }
        Ok(CommitSignatureCheck {
            signature,
            committer,
            notes,
        })
    }
}
