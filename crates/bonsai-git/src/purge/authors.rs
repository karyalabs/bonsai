//! Fix Authors in History: change a name and email on every commit and
//! tag, such as a work email used in a personal project.
//!
//! It rides on the purge machinery: the same blockers, safety backup,
//! `git fast-export` and `git fast-import` round trip and clean-up, with a
//! stream filter that only rewrites `author`, `committer` and `tagger`
//! lines. Stashes are kept: they still apply on the new history.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

use super::{PurgeBlocker, RefChange, read_marks, ref_changes};
use crate::{Error, Repository, Result};

/// A name and email as Git records them on a commit or tag.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

impl Identity {
    #[must_use]
    pub fn new(name: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            email: email.into(),
        }
    }

    /// The same person: the same name, and the same email ignoring case,
    /// as Git compares emails.
    #[must_use]
    pub fn matches(&self, name: &str, email: &str) -> bool {
        self.name == name && self.email.eq_ignore_ascii_case(email)
    }
}

impl std::fmt::Display for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} <{}>", self.name, self.email)
    }
}

/// An identity in history and how many commits it authored or committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryIdentity {
    pub identity: Identity,
    pub commits: usize,
}

/// What a rewrite of these identities would touch, for the review step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorScan {
    /// Commits the identities authored or committed.
    pub commits: usize,
    /// Annotated tags they made.
    pub tags: usize,
    /// Branches, tags and remote-tracking refs whose history changes.
    pub refs: Vec<String>,
    pub blockers: Vec<PurgeBlocker>,
}

impl AuthorScan {
    #[must_use]
    pub fn found(&self) -> bool {
        self.commits + self.tags > 0
    }
}

/// The outcome of a rewrite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorReport {
    /// The safety backup bundle.
    pub backup: PathBuf,
    /// Commits that now have a new ID.
    pub commits_rewritten: usize,
    /// Author, committer and tagger lines changed.
    pub lines_changed: usize,
    pub refs: Vec<RefChange>,
}

/// The phase a running rewrite is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorStep {
    Backup,
    Rewrite,
    Cleanup,
}

impl Repository {
    /// Every identity that authored or committed a commit on a branch, tag
    /// or remote branch, most commits first.
    pub fn history_identities(&self) -> Result<Vec<HistoryIdentity>> {
        let output = self.git_out([
            "log",
            "--exclude=refs/stash",
            "--exclude=refs/bonsai/*",
            "--all",
            "--format=%an%x1f%ae%x1f%cn%x1f%ce",
        ])?;
        let mut counts: HashMap<Identity, usize> = HashMap::new();
        for line in String::from_utf8_lossy(&output).lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [an, ae, cn, ce] = fields[..] else {
                continue;
            };
            let author = Identity::new(an, ae);
            let committer = Identity::new(cn, ce);
            let same = committer.matches(an, ae);
            *counts.entry(author).or_default() += 1;
            if !same {
                *counts.entry(committer).or_default() += 1;
            }
        }
        let mut out: Vec<HistoryIdentity> = counts
            .into_iter()
            .map(|(identity, commits)| HistoryIdentity { identity, commits })
            .collect();
        out.sort_by(|a, b| {
            b.commits
                .cmp(&a.commits)
                .then_with(|| a.identity.cmp(&b.identity))
        });
        Ok(out)
    }

    /// The name and email new commits here get, if both are set.
    pub fn current_identity(&self) -> Result<Option<Identity>> {
        let read = |key: &str| -> Result<String> {
            Ok(self
                .git()
                .run_unchecked(
                    &self
                        .git()
                        .command(["config", "--get", key])
                        .cwd(self.root()),
                )?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        let (name, email) = (read("user.name")?, read("user.email")?);
        Ok((!name.is_empty() && !email.is_empty()).then(|| Identity::new(name, email)))
    }

    /// Counts what changing `from` would rewrite and what blocks it now.
    pub fn author_rewrite_scan(&self, from: &[Identity]) -> Result<AuthorScan> {
        Ok(self.author_plan(from)?.0)
    }

    /// The scan, and the unchanged commits the export stops at: parents of
    /// the first changed commits, and the targets of changed tags. History
    /// before them keeps its hashes and signatures.
    fn author_plan(&self, from: &[Identity]) -> Result<(AuthorScan, BTreeSet<String>)> {
        let blockers = self.purge_blockers()?;
        if from.is_empty() || blockers.contains(&PurgeBlocker::NoCommits) {
            let scan = AuthorScan {
                blockers,
                ..AuthorScan::default()
            };
            return Ok((scan, BTreeSet::new()));
        }
        let matches = |name: &str, email: &str| from.iter().any(|i| i.matches(name, email));
        // Parents come before children, so a commit is changed when it
        // matches or any parent was changed.
        let output = self.git_out([
            "log",
            "--exclude=refs/stash",
            "--exclude=refs/bonsai/*",
            "--all",
            "--topo-order",
            "--reverse",
            "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%cn%x1f%ce",
        ])?;
        let mut changed: HashSet<String> = HashSet::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut boundary: BTreeSet<String> = BTreeSet::new();
        let mut commits = 0;
        for line in String::from_utf8_lossy(&output).lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [oid, parents, an, ae, cn, ce] = fields[..] else {
                continue;
            };
            let own = matches(an, ae) || matches(cn, ce);
            if own {
                commits += 1;
            }
            let parents: Vec<&str> = parents.split(' ').filter(|p| !p.is_empty()).collect();
            if own || parents.iter().any(|p| changed.contains(*p)) {
                changed.insert(oid.to_owned());
                boundary.extend(
                    parents
                        .iter()
                        .filter(|p| !changed.contains(**p))
                        .map(|p| (*p).to_owned()),
                );
            }
            seen.insert(oid.to_owned());
        }
        let output = self.git_out([
            "for-each-ref",
            "--format=%(refname)%1f%(objecttype)%1f%(objectname)%1f%(*objectname)%1f%(taggername)%1f%(taggeremail:trim)%1f%(symref)",
        ])?;
        let mut tags = 0;
        let mut refs = Vec::new();
        for line in String::from_utf8_lossy(&output).lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [name, kind, oid, peeled, tagger, tagger_email, symref] = fields[..] else {
                continue;
            };
            if !symref.is_empty() || name == "refs/stash" || name.starts_with("refs/bonsai/") {
                continue;
            }
            let by_them = kind == "tag" && matches(tagger, tagger_email);
            if by_them {
                tags += 1;
            }
            let target = if kind == "tag" { peeled } else { oid };
            if by_them || changed.contains(target) {
                refs.push(name.to_owned());
            }
            if by_them && !changed.contains(target) && seen.contains(target) {
                boundary.insert(target.to_owned());
            }
        }
        let scan = AuthorScan {
            commits,
            tags,
            refs,
            blockers,
        };
        Ok((scan, boundary))
    }

    /// Changes every author, committer and tagger in `from` to `to` on all
    /// branches, tags and remote branches, after writing a safety backup to
    /// `backup_dir`. `progress` hears each phase as it starts. It never
    /// pushes.
    pub fn rewrite_authors(
        &self,
        from: &[Identity],
        to: &Identity,
        backup_dir: &Path,
        progress: &dyn Fn(AuthorStep),
    ) -> Result<AuthorReport> {
        let refused = |message: &str| Error::Purge {
            message: message.to_owned(),
            backup: None,
        };
        if to.name.trim().is_empty() || to.email.trim().is_empty() {
            return Err(refused("Enter the new name and email."));
        }
        if [&to.name, &to.email]
            .iter()
            .any(|s| s.contains(['<', '>', '\n']))
        {
            return Err(refused(
                "A name or email can't contain <, > or a line break.",
            ));
        }
        let from: Vec<Identity> = from.iter().filter(|i| *i != to).cloned().collect();
        let (scan, boundary) = self.author_plan(&from)?;
        if let Some(blocker) = scan.blockers.first() {
            return Err(refused(&blocker.message()));
        }
        if !scan.found() {
            return Err(refused(
                "No commit or tag in this repository's history has those identities.",
            ));
        }

        progress(AuthorStep::Backup);
        let backup = self.write_backup(backup_dir, &[])?;
        let failed = |error: Error| Error::Purge {
            message: error.to_string(),
            backup: Some(backup.clone()),
        };

        progress(AuthorStep::Rewrite);
        let refs_before = self.refs().map_err(failed)?;
        let detached_head = self.detached_head().map_err(failed)?;
        // Only the refs that change, from the first changed commits on:
        // the rest of history isn't exported, so it keeps its hashes and
        // signatures.
        let mut args: Vec<String> = [
            "fast-export",
            "--no-data",
            "--signed-tags=strip",
            "--tag-of-filtered-object=rewrite",
            "--reference-excluded-parents",
            "--reencode=yes",
            "--show-original-ids",
            "--use-done-feature",
        ]
        .map(str::to_owned)
        .to_vec();
        args.extend(scan.refs.iter().cloned());
        args.extend(boundary.iter().map(|oid| format!("^{oid}")));
        let export = self.git_out(args).map_err(failed)?;
        let rewritten = rewrite_stream(&export, &from, to).map_err(|message| Error::Purge {
            message: format!("Bonsai could not read Git's history export: {message}"),
            backup: Some(backup.clone()),
        })?;
        drop(export);
        let marks = self.git_dir().join("bonsai-authors-marks");
        let mut flag = OsString::from("--export-marks=");
        flag.push(&marks);
        self.git()
            .run(
                &self
                    .git()
                    .command([
                        OsString::from("fast-import"),
                        "--force".into(),
                        "--quiet".into(),
                        flag,
                    ])
                    .cwd(self.root())
                    .stdin(rewritten.output),
            )
            .map_err(failed)?;
        let mark_oids = read_marks(&marks);
        let _ = std::fs::remove_file(&marks);

        progress(AuthorStep::Cleanup);
        let old_to_new: HashMap<&str, Option<String>> = rewritten
            .originals
            .iter()
            .map(|(old, mark)| (old.as_str(), mark_oids.get(mark).cloned()))
            .collect();
        self.clean_up(&[], detached_head.as_ref(), &old_to_new, &[])
            .map_err(failed)?;

        let leftover = self.author_rewrite_scan(&from).map_err(failed)?;
        if leftover.found() {
            return Err(failed(Error::Refused(format!(
                "{} commits and {} tags still have the old identity after the rewrite.",
                leftover.commits, leftover.tags
            ))));
        }
        let refs_after = self.refs().map_err(failed)?;
        let commits_rewritten = old_to_new
            .iter()
            .filter(|(old, new)| new.as_deref().is_some_and(|new| new != **old))
            .count();
        Ok(AuthorReport {
            backup,
            commits_rewritten,
            lines_changed: rewritten.lines_changed,
            refs: ref_changes(&refs_before, &refs_after),
        })
    }
}

/// A fast-export stream with identities replaced.
#[derive(Debug, Default)]
pub(crate) struct Rewritten {
    pub output: Vec<u8>,
    /// Each commit's original ID and its mark in the new stream.
    pub originals: Vec<(String, String)>,
    pub lines_changed: usize,
}

/// Copies `stream` byte for byte, except `author`, `committer` and
/// `tagger` lines whose identity is in `from`, which get `to` with their
/// original date. Data blocks (messages) are copied untouched.
pub(crate) fn rewrite_stream(
    stream: &[u8],
    from: &[Identity],
    to: &Identity,
) -> Result<Rewritten, String> {
    let mut out = Rewritten {
        output: Vec::with_capacity(stream.len()),
        ..Rewritten::default()
    };
    let mut pos = 0;
    // The mark of the commit being read, waiting for its original-oid.
    let mut mark: Option<String> = None;
    let mut in_commit = false;
    while pos < stream.len() {
        let end = stream[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(stream.len(), |n| pos + n);
        let line = &stream[pos..end];
        pos = (end + 1).min(stream.len());
        if let Some(count) = line.strip_prefix(b"data ") {
            let count: usize = std::str::from_utf8(count)
                .ok()
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| {
                    format!("unsupported data line {}", String::from_utf8_lossy(line))
                })?;
            let body_end = pos
                .checked_add(count)
                .filter(|&e| e <= stream.len())
                .ok_or("data block runs past the end of the stream")?;
            out.output.extend_from_slice(line);
            out.output.push(b'\n');
            out.output.extend_from_slice(&stream[pos..body_end]);
            pos = body_end;
            continue;
        }
        if line.starts_with(b"commit ") {
            mark = None;
            in_commit = true;
        } else if line.starts_with(b"tag ") || line.starts_with(b"reset ") {
            in_commit = false;
        } else if let Some(m) = line.strip_prefix(b"mark ") {
            mark = Some(String::from_utf8_lossy(m).into_owned());
        } else if let Some(oid) = line.strip_prefix(b"original-oid ") {
            if let Some(mark) = mark.take().filter(|_| in_commit) {
                out.originals
                    .push((String::from_utf8_lossy(oid).into_owned(), mark));
            }
        } else if let Some(rewritten) = rewrite_person(line, from, to) {
            out.output.extend_from_slice(&rewritten);
            out.output.push(b'\n');
            out.lines_changed += 1;
            continue;
        }
        out.output.extend_from_slice(line);
        if end < stream.len() {
            out.output.push(b'\n');
        }
    }
    Ok(out)
}

/// `author|committer|tagger Name <email> when` with `to` in place of a
/// matching identity, or `None` to keep the line.
fn rewrite_person(line: &[u8], from: &[Identity], to: &Identity) -> Option<Vec<u8>> {
    let keyword = [&b"author "[..], b"committer ", b"tagger "]
        .into_iter()
        .find(|k| line.starts_with(k))?;
    let rest = &line[keyword.len()..];
    let open = rest.iter().position(|&b| b == b'<')?;
    let close = open + rest[open..].iter().position(|&b| b == b'>')?;
    let name = String::from_utf8_lossy(rest[..open].strip_suffix(b" ").unwrap_or(&rest[..open]));
    let email = String::from_utf8_lossy(&rest[open + 1..close]);
    if !from.iter().any(|i| i.matches(&name, &email)) {
        return None;
    }
    let mut out = keyword.to_vec();
    out.extend_from_slice(to.name.as_bytes());
    out.extend_from_slice(b" <");
    out.extend_from_slice(to.email.as_bytes());
    out.push(b'>');
    out.extend_from_slice(&rest[close + 1..]);
    Some(out)
}

/// For tests: the identities in a stream by keyword.
#[cfg(test)]
fn people(stream: &[u8]) -> std::collections::BTreeMap<String, usize> {
    let mut out = std::collections::BTreeMap::new();
    for line in stream.split(|&b| b == b'\n') {
        for keyword in ["author ", "committer ", "tagger "] {
            if let Some(rest) = line.strip_prefix(keyword.as_bytes()) {
                let end = rest
                    .iter()
                    .position(|&b| b == b'>')
                    .map_or(rest.len(), |n| n + 1);
                *out.entry(String::from_utf8_lossy(&rest[..end]).into_owned())
                    .or_default() += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &[u8] = b"feature done\nreset refs/heads/main\ncommit refs/heads/main\nmark :1\noriginal-oid aaaa\nauthor Old Name <OLD@example.com> 1700000000 +0100\ncommitter Other <other@example.com> 1700000001 +0000\ndata 34\nauthor Old Name <old@example.com>\n\ntag v1\nfrom :1\noriginal-oid bbbb\ntagger Old Name <old@example.com> 1700000002 +0000\ndata 3\nv1\n\ndone\n";

    #[test]
    fn rewrites_matching_people_and_leaves_messages() {
        let from = [Identity::new("Old Name", "old@example.com")];
        let to = Identity::new("New", "new@example.com");
        let out = rewrite_stream(STREAM, &from, &to).unwrap();
        let text = String::from_utf8(out.output.clone()).unwrap();
        assert!(text.contains("author New <new@example.com> 1700000000 +0100\n"));
        assert!(text.contains("tagger New <new@example.com> 1700000002 +0000\n"));
        assert!(text.contains("committer Other <other@example.com> 1700000001 +0000\n"));
        // The message mentions the old identity and stays as it was.
        assert!(text.contains("data 34\nauthor Old Name <old@example.com>\n"));
        assert_eq!(out.lines_changed, 2);
        assert_eq!(out.originals, [("aaaa".to_owned(), ":1".to_owned())]);
        assert_eq!(
            out.output.len(),
            STREAM.len() - 2 * ("Old Name <OLD@example.com>".len() - "New <new@example.com>".len())
        );
        assert_eq!(
            people(&out.output).get("Old Name <old@example.com>"),
            Some(&1),
            "only the line in the message is left"
        );
    }

    #[test]
    fn a_name_alone_or_an_email_alone_is_not_a_match() {
        let to = Identity::new("New", "new@example.com");
        for from in [
            Identity::new("Old Name", "else@example.com"),
            Identity::new("Someone", "old@example.com"),
        ] {
            let out = rewrite_stream(STREAM, &[from], &to).unwrap();
            assert_eq!(out.output, STREAM);
        }
    }
}
