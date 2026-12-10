//! `.mailmap`: show several names and emails in history as one person,
//! without rewriting anything. Git reads it for log, blame and shortlog.

use crate::{Error, Identity, Repository, Result};

/// One `.mailmap` line, read loosely: the identity it shows and the one it
/// matches in commits. A missing name matches or keeps any name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    proper_name: Option<String>,
    proper_email: Option<String>,
    commit_name: Option<String>,
    commit_email: String,
}

/// Reads a `.mailmap` line the way Git does: up to two `Name <email>`
/// pairs, the last one being what commits have. A line starting with `#`
/// is a comment; a `#` anywhere else is part of a name or email.
fn parse_line(line: &str) -> Option<Entry> {
    if line.starts_with('#') {
        return None;
    }
    let mut pairs = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        let close = rest[open..].find('>')? + open;
        let name = rest[..open].trim();
        pairs.push((
            (!name.is_empty()).then(|| name.to_owned()),
            rest[open + 1..close].to_owned(),
        ));
        rest = &rest[close + 1..];
    }
    match pairs.as_slice() {
        [(name, email)] => Some(Entry {
            proper_name: name.clone(),
            proper_email: None,
            commit_name: None,
            commit_email: email.clone(),
        }),
        [(proper_name, proper_email), (commit_name, commit_email), ..] => Some(Entry {
            proper_name: proper_name.clone(),
            proper_email: Some(proper_email.clone()),
            commit_name: commit_name.clone(),
            commit_email: commit_email.clone(),
        }),
        _ => None,
    }
}

impl Entry {
    /// Whether this line matches `identity` in commits, as Git compares:
    /// both case-insensitively.
    fn applies_to(&self, identity: &Identity) -> bool {
        self.commit_email.eq_ignore_ascii_case(&identity.email)
            && self
                .commit_name
                .as_ref()
                .is_none_or(|name| name.eq_ignore_ascii_case(&identity.name))
    }
}

/// An empty name would make a line for every name with that email.
fn check(identity: &Identity) -> Result<()> {
    let bad = |text: &str| text.contains(['<', '>', '\n', '\r']) || text.trim().is_empty();
    if bad(&identity.name) || bad(&identity.email) {
        return Err(Error::Refused(format!(
            "\u{201c}{identity}\u{201d} can't go in .mailmap: names and emails there can't be empty or contain <, > or line breaks."
        )));
    }
    Ok(())
}

/// What taking identities out of `.mailmap` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MailmapSeparated {
    /// Lines taken out.
    pub removed: usize,
    /// How many of them were for a whole email, so they also covered
    /// other names with it.
    pub whole_emails: usize,
}

impl Repository {
    fn mailmap_path(&self) -> std::path::PathBuf {
        self.root().join(".mailmap")
    }

    /// The `.mailmap` Git reads, if Bonsai can safely change it.
    fn read_mailmap(&self) -> Result<String> {
        let refuse = |why: &str| {
            Err(Error::Refused(format!(
                "Bonsai can't change .mailmap: {why}"
            )))
        };
        if self.is_bare() {
            return refuse("a bare repository reads it from the checked-out commit, not a file.");
        }
        let path = self.mailmap_path();
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && !meta.file_type().is_file()
        {
            return refuse("it's a link or not a plain file, and Git doesn't read links there.");
        }
        let flags = self
            .git()
            .run(
                &self
                    .git()
                    .command(["ls-files", "-t", "--", ".mailmap"])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        if flags.starts_with("S ") {
            return refuse(
                "it's left out of the working tree (sparse checkout or skip-worktree), so the committed one would look replaced.",
            );
        }
        match std::fs::read(&path) {
            Ok(bytes) => String::from_utf8(bytes).or_else(|_| {
                refuse("it isn't UTF-8, and rewriting it would damage the names in it.")
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(source) => Err(Error::Io {
                path: self.mailmap_path(),
                source,
            }),
        }
    }

    fn write_mailmap(&self, lines: &[String], crlf: bool) -> Result<()> {
        let ending = if crlf { "\r\n" } else { "\n" };
        let mut text = lines.join(ending);
        if !text.is_empty() {
            text.push_str(ending);
        }
        // Written aside and moved over, so it's never half written.
        let path = self.mailmap_path();
        let aside = self.root().join(".mailmap.bonsai-new");
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        std::fs::write(&aside, text).map_err(io)?;
        std::fs::rename(&aside, &path).map_err(|source| {
            let _ = std::fs::remove_file(&aside);
            io(source)
        })?;
        Ok(())
    }

    /// How history shows each identity, with every mailmap Git reads
    /// applied (`.mailmap`, `mailmap.file`, `mailmap.blob`).
    pub fn mailmap_names(&self, identities: &[Identity]) -> Result<Vec<Identity>> {
        let mut shown = Vec::with_capacity(identities.len());
        for chunk in identities.chunks(100) {
            let mut args = vec!["check-mailmap".to_owned(), "--".to_owned()];
            args.extend(chunk.iter().map(ToString::to_string));
            let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
            let text = output.stdout_lossy();
            let lines: Vec<&str> = text.lines().collect();
            if lines.len() != chunk.len() {
                return Err(Error::Refused(
                    "Git's mailmap answer didn't match the names asked about.".to_owned(),
                ));
            }
            for (line, asked) in lines.into_iter().zip(chunk) {
                // `Name <email>`, or `<email>` alone for no name.
                let parsed = line.strip_suffix('>').and_then(|line| {
                    let open = line.rfind('<')?;
                    let name = line[..open].strip_suffix(' ').unwrap_or(&line[..open]);
                    Some(Identity::new(name, &line[open + 1..]))
                });
                shown.push(parsed.unwrap_or_else(|| asked.clone()));
            }
        }
        Ok(shown)
    }

    /// Shows each of `from` as `to` in history, by writing a line per
    /// identity in `.mailmap` at the top of the repository. Lines that
    /// already matched exactly that name and email are replaced. Returns
    /// how many lines it wrote.
    pub fn combine_in_mailmap(&self, to: &Identity, from: &[Identity]) -> Result<usize> {
        check(to)?;
        if to.name.starts_with('#') {
            return Err(Error::Refused(
                "A name starting with # can't lead a .mailmap line: Git would read it as a comment.".to_owned(),
            ));
        }
        for identity in from {
            check(identity)?;
        }
        let text = self.read_mailmap()?;
        let crlf = text.contains("\r\n");
        let mut lines: Vec<String> = text
            .lines()
            .map(|line| line.trim_end_matches('\r').to_owned())
            .collect();
        let from: Vec<&Identity> = from.iter().filter(|identity| *identity != to).collect();
        lines.retain(|line| {
            parse_line(line).is_none_or(|entry| {
                // Only lines for exactly these names: an email-only line
                // also covers other names.
                entry.commit_name.is_none()
                    || !from.iter().any(|identity| entry.applies_to(identity))
            })
        });
        for identity in &from {
            lines.push(format!("{to} {identity}"));
        }
        self.write_mailmap(&lines, crlf)?;
        Ok(from.len())
    }

    /// Takes out every `.mailmap` line that matches one of `identities`,
    /// so history shows them as recorded again. Lines for a whole email
    /// cover every name with that email. Returns how many lines went.
    pub fn separate_in_mailmap(&self, identities: &[Identity]) -> Result<MailmapSeparated> {
        let text = self.read_mailmap()?;
        let crlf = text.contains("\r\n");
        let mut lines: Vec<String> = text
            .lines()
            .map(|line| line.trim_end_matches('\r').to_owned())
            .collect();
        let mut separated = MailmapSeparated::default();
        lines.retain(|line| {
            let Some(entry) = parse_line(line) else {
                return true;
            };
            if identities.iter().any(|identity| entry.applies_to(identity)) {
                separated.removed += 1;
                if entry.commit_name.is_none() {
                    separated.whole_emails += 1;
                }
                return false;
            }
            true
        });
        if separated.removed > 0 {
            self.write_mailmap(&lines, crlf)?;
        }
        Ok(separated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_line_form() {
        assert_eq!(
            parse_line("Ada <ada@x.io>"),
            Some(Entry {
                proper_name: Some("Ada".into()),
                proper_email: None,
                commit_name: None,
                commit_email: "ada@x.io".into(),
            })
        );
        assert_eq!(
            parse_line("<ada@x.io> <old@x.io>"),
            Some(Entry {
                proper_name: None,
                proper_email: Some("ada@x.io".into()),
                commit_name: None,
                commit_email: "old@x.io".into(),
            })
        );
        let full = parse_line("Ada L <ada@x.io> ada <OLD@x.io>").unwrap();
        assert!(full.applies_to(&Identity::new("ADA", "old@x.io")));
        assert!(!full.applies_to(&Identity::new("Bo", "old@x.io")));
        assert_eq!(parse_line("# just a comment"), None);
        // Only a leading `#` starts a comment.
        let hash = parse_line("Proper <p@x> Foo #1 <foo@x>").unwrap();
        assert!(hash.applies_to(&Identity::new("Foo #1", "foo@x")));
        assert_eq!(parse_line(""), None);
    }

    #[test]
    fn refuses_what_mailmap_cant_hold() {
        assert!(check(&Identity::new("A <b>", "a@x")).is_err());
        assert!(check(&Identity::new("A", "a#b@x")).is_ok());
        assert!(check(&Identity::new("", "a@x")).is_err());
        assert!(check(&Identity::new("A", "a@x")).is_ok());
    }
}
