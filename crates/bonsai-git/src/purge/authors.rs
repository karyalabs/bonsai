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

    /// Exactly this name and email. Case variants are separate identities
    /// in the picker, so changing only the case of an email works.
    #[must_use]
    pub fn matches(&self, name: &str, email: &str) -> bool {
        self.name == name && self.email == email
    }
}

impl std::fmt::Display for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} <{}>", self.name, self.email)
    }
}

/// An identity in history: how many commits it authored or committed, and
/// how many annotated tags it made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryIdentity {
    pub identity: Identity,
    pub commits: usize,
    pub tags: usize,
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
    /// or remote branch, or made an annotated tag, most commits first.
    pub fn history_identities(&self) -> Result<Vec<HistoryIdentity>> {
        let output = self.git_out([
            "--no-replace-objects",
            "log",
            "--encoding=UTF-8",
            "--exclude=refs/stash",
            "--exclude=refs/bonsai/*",
            "--all",
            "--format=%an%x1f%ae%x1f%cn%x1f%ce",
        ])?;
        let mut counts: HashMap<Identity, (usize, usize)> = HashMap::new();
        for line in String::from_utf8_lossy(&output).lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [an, ae, cn, ce] = fields[..] else {
                continue;
            };
            let author = Identity::new(an, ae);
            let same = author.matches(cn, ce);
            counts.entry(author).or_default().0 += 1;
            if !same {
                counts.entry(Identity::new(cn, ce)).or_default().0 += 1;
            }
        }
        for tag in self.tag_objects()? {
            if let Some(tagger) = tag.tagger {
                counts.entry(tagger).or_default().1 += 1;
            }
        }
        let mut out: Vec<HistoryIdentity> = counts
            .into_iter()
            .map(|(identity, (commits, tags))| HistoryIdentity {
                identity,
                commits,
                tags,
            })
            .collect();
        out.sort_by(|a, b| {
            (b.commits + b.tags)
                .cmp(&(a.commits + a.tags))
                .then_with(|| a.identity.cmp(&b.identity))
        });
        Ok(out)
    }

    /// Every ref (no stashes, Bonsai's own or symbolic refs) with what it
    /// points at: for an annotated tag, its tagger and the object it
    /// finally peels to, through tags of tags.
    fn tag_objects(&self) -> Result<Vec<RefTarget>> {
        let output = self.git_out([
            "--no-replace-objects",
            "for-each-ref",
            "--format=%(refname)%1f%(objecttype)%1f%(objectname)%1f%(*objecttype)%1f%(*objectname)%1f%(taggername)%1f%(taggeremail:trim)%1f%(symref)",
        ])?;
        let mut out = Vec::new();
        for line in String::from_utf8_lossy(&output).lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [name, kind, oid, peeled_kind, peeled, tagger, email, symref] = fields[..] else {
                continue;
            };
            if !symref.is_empty() || name == "refs/stash" || name.starts_with("refs/bonsai/") {
                continue;
            }
            let (target_kind, target) = match (kind, peeled_kind) {
                ("tag", "tag") => {
                    // A tag of a tag: peel all the way.
                    let target = self.git_out([
                        "--no-replace-objects",
                        "rev-parse",
                        "--verify",
                        &format!("{oid}^{{}}"),
                    ])?;
                    let target = String::from_utf8_lossy(&target).trim().to_owned();
                    let kind = self.git_out(["--no-replace-objects", "cat-file", "-t", &target])?;
                    (String::from_utf8_lossy(&kind).trim().to_owned(), target)
                }
                ("tag", _) => (peeled_kind.to_owned(), peeled.to_owned()),
                _ => (kind.to_owned(), oid.to_owned()),
            };
            out.push(RefTarget {
                name: name.to_owned(),
                tagger: (kind == "tag").then(|| Identity::new(tagger, email)),
                target,
                target_is_commit: target_kind == "commit",
            });
        }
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

    /// The scan, the unchanged commits the export stops at (parents of the
    /// first changed commits, and the targets of changed tags), and what
    /// the stream filter needs to know per commit. History before the
    /// boundary keeps its hashes and signatures.
    fn author_plan(&self, from: &[Identity]) -> Result<(AuthorScan, BTreeSet<String>, Plan)> {
        let mut blockers = self.purge_blockers()?;
        if let Some(head) = self.detached_head()? {
            let holders = self.git_out([
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                head.as_str(),
            ])?;
            let held = String::from_utf8_lossy(&holders)
                .lines()
                .any(|name| name != "refs/stash" && !name.starts_with("refs/bonsai/"));
            if !held {
                blockers.push(PurgeBlocker::DetachedOffBranch);
            }
        }
        let mut plan = Plan::default();
        if from.is_empty() || blockers.contains(&PurgeBlocker::NoCommits) {
            let scan = AuthorScan {
                blockers,
                ..AuthorScan::default()
            };
            return Ok((scan, BTreeSet::new(), plan));
        }
        let matches = |name: &str, email: &str| from.iter().any(|i| i.matches(name, email));
        // Parents come before children, so a commit is changed when it
        // matches or any parent was changed. Names come in UTF-8 whatever
        // the commit's own encoding.
        let output = self.git_out([
            "--no-replace-objects",
            "log",
            "--encoding=UTF-8",
            "--exclude=refs/stash",
            "--exclude=refs/bonsai/*",
            "--all",
            "--topo-order",
            "--reverse",
            "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%e",
        ])?;
        let mut changed: HashSet<String> = HashSet::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut boundary: BTreeSet<String> = BTreeSet::new();
        let mut commits = 0;
        for line in String::from_utf8_lossy(&output).lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [oid, parents, an, ae, cn, ce, encoding] = fields[..] else {
                continue;
            };
            let (author, committer) = (matches(an, ae), matches(cn, ce));
            if author {
                plan.authors.insert(oid.to_owned());
            }
            if committer {
                plan.committers.insert(oid.to_owned());
            }
            if !encoding.is_empty() && !is_utf8(encoding) {
                plan.legacy.insert(
                    oid.to_owned(),
                    (Identity::new(an, ae), Identity::new(cn, ce)),
                );
            }
            let own = author || committer;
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
        let mut tags = 0;
        let mut refs = Vec::new();
        for found in self.tag_objects()? {
            // Git can't export a tag of a tree or blob, so it's left alone.
            if !found.target_is_commit {
                continue;
            }
            let by_them = found
                .tagger
                .as_ref()
                .is_some_and(|t| matches(&t.name, &t.email));
            if by_them {
                tags += 1;
            }
            if by_them || changed.contains(&found.target) {
                refs.push(found.name);
            }
            if by_them && !changed.contains(&found.target) && seen.contains(&found.target) {
                boundary.insert(found.target);
            }
        }
        let scan = AuthorScan {
            commits,
            tags,
            refs,
            blockers,
        };
        Ok((scan, boundary, plan))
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
        let (scan, boundary, plan) = self.author_plan(&from)?;
        if let Some(blocker) = scan.blockers.first() {
            return Err(refused(&blocker.authors_message()));
        }
        if !scan.found() {
            return Err(refused(
                "No commit or tag in this repository's history has those identities.",
            ));
        }

        progress(AuthorStep::Backup);
        // Clean-up stores the stashes again; the backup keeps them too.
        let stashes: Vec<(usize, crate::Oid)> =
            self.stash_oids()?.into_iter().enumerate().collect();
        let backup = self.write_backup(backup_dir, &stashes)?;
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
        // Messages are re-encoded to UTF-8, which drops each commit's
        // encoding header; the stream filter writes its names in UTF-8 too.
        let mut args: Vec<String> = [
            "--no-replace-objects",
            "fast-export",
            "--no-data",
            "--signed-tags=strip",
            "--tag-of-filtered-object=rewrite",
            "--reference-excluded-parents",
            "--mark-tags",
            "--reencode=yes",
            "--show-original-ids",
            "--use-done-feature",
        ]
        .map(str::to_owned)
        .to_vec();
        args.extend(scan.refs.iter().cloned());
        args.extend(boundary.iter().map(|oid| format!("^{oid}")));
        let export = self.git_out(args).map_err(failed)?;
        let rewritten =
            rewrite_stream(&export, &plan, &from, to).map_err(|message| Error::Purge {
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
        // Before the clean-up deletes the old commits. When this fails, the
        // rest still finishes, and says so at the end.
        let notes = self.carry_notes(
            old_to_new
                .iter()
                .filter_map(|(old, new)| Some((*old, new.as_deref()?))),
            Some(to),
        );
        self.clean_up(&[], detached_head.as_ref(), &old_to_new, &[])
            .map_err(failed)?;

        let leftover = self.author_rewrite_scan(&from).map_err(failed)?;
        if leftover.found() {
            return Err(failed(Error::Refused(format!(
                "{} commits and {} tags still have the old identity after the rewrite.",
                leftover.commits, leftover.tags
            ))));
        }
        notes.map_err(failed)?;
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

/// What the stream filter does per commit, from the scan.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// Commits whose author is to change.
    pub authors: HashSet<String>,
    /// Commits whose committer is to change.
    pub committers: HashSet<String>,
    /// Commits in another encoding than UTF-8, with their author and
    /// committer in UTF-8. The export re-encodes their messages and drops
    /// the encoding, so their names are written in UTF-8 as well.
    pub legacy: HashMap<String, (Identity, Identity)>,
}

fn is_utf8(encoding: &str) -> bool {
    encoding.eq_ignore_ascii_case("utf-8") || encoding.eq_ignore_ascii_case("utf8")
}

/// A fast-export stream with identities replaced.
#[derive(Debug, Default)]
pub(crate) struct Rewritten {
    pub output: Vec<u8>,
    /// Each commit's original ID and its mark in the new stream.
    pub originals: Vec<(String, String)>,
    pub lines_changed: usize,
}

/// Copies `stream` byte for byte, except: commits' `author` and
/// `committer` lines that `plan` marks get `to`, and those of commits in
/// another encoding get their UTF-8 names; `tagger` lines with an identity
/// in `from` get `to`. Dates stay. Data blocks (messages) are copied
/// untouched.
pub(crate) fn rewrite_stream(
    stream: &[u8],
    plan: &Plan,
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
    // The original ID of the commit being read.
    let mut oid: Option<String> = None;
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
        let mut replaced = None;
        if line.starts_with(b"commit ") {
            mark = None;
            oid = None;
            in_commit = true;
        } else if line.starts_with(b"tag ") || line.starts_with(b"reset ") {
            in_commit = false;
            oid = None;
        } else if let Some(m) = line.strip_prefix(b"mark ") {
            mark = Some(String::from_utf8_lossy(m).into_owned());
        } else if let Some(original) = line.strip_prefix(b"original-oid ") {
            let original = String::from_utf8_lossy(original).into_owned();
            if in_commit {
                if let Some(mark) = mark.take() {
                    out.originals.push((original.clone(), mark));
                }
                oid = Some(original);
            }
        } else if in_commit {
            let current = oid.as_deref().unwrap_or_default();
            let legacy = plan.legacy.get(current);
            if line.starts_with(b"author ") {
                replaced = if plan.authors.contains(current) {
                    out.lines_changed += 1;
                    replace_person(line, to)
                } else {
                    legacy.and_then(|(author, _)| replace_person(line, author))
                };
            } else if line.starts_with(b"committer ") {
                replaced = if plan.committers.contains(current) {
                    out.lines_changed += 1;
                    replace_person(line, to)
                } else {
                    legacy.and_then(|(_, committer)| replace_person(line, committer))
                };
            }
        } else if line.starts_with(b"tagger ")
            && person(line)
                .is_some_and(|(name, email)| from.iter().any(|i| i.matches(&name, &email)))
        {
            out.lines_changed += 1;
            replaced = replace_person(line, to);
        }
        out.output
            .extend_from_slice(replaced.as_deref().unwrap_or(line));
        if end < stream.len() {
            out.output.push(b'\n');
        }
    }
    Ok(out)
}

/// The name and email on an `author`, `committer` or `tagger` line.
fn person(line: &[u8]) -> Option<(String, String)> {
    let start = line.iter().position(|&b| b == b' ')? + 1;
    let rest = &line[start..];
    let open = rest.iter().position(|&b| b == b'<')?;
    let close = open + rest[open..].iter().position(|&b| b == b'>')?;
    let name = rest[..open].strip_suffix(b" ").unwrap_or(&rest[..open]);
    Some((
        String::from_utf8_lossy(name).into_owned(),
        String::from_utf8_lossy(&rest[open + 1..close]).into_owned(),
    ))
}

/// `keyword Name <email> when` with `who` in place of the name and email.
fn replace_person(line: &[u8], who: &Identity) -> Option<Vec<u8>> {
    let start = line.iter().position(|&b| b == b' ')? + 1;
    let rest = &line[start..];
    let open = rest.iter().position(|&b| b == b'<')?;
    let close = open + rest[open..].iter().position(|&b| b == b'>')?;
    let mut out = line[..start].to_vec();
    out.extend_from_slice(who.name.as_bytes());
    out.extend_from_slice(b" <");
    out.extend_from_slice(who.email.as_bytes());
    out.push(b'>');
    out.extend_from_slice(&rest[close + 1..]);
    Some(out)
}

/// A ref and what it points at; see [`Repository::tag_objects`].
struct RefTarget {
    name: String,
    /// An annotated tag's tagger.
    tagger: Option<Identity>,
    /// The commit (or other object) it finally points at.
    target: String,
    target_is_commit: bool,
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

    const STREAM: &[u8] = b"feature done\nreset refs/heads/main\ncommit refs/heads/main\nmark :1\noriginal-oid aaaa\nauthor Old Name <old@example.com> 1700000000 +0100\ncommitter Other <other@example.com> 1700000001 +0000\ndata 34\nauthor Old Name <old@example.com>\n\ncommit refs/heads/main\nmark :2\noriginal-oid cccc\nauthor Jos\xe9 <jose@example.com> 1700000003 +0000\ncommitter Jos\xe9 <jose@example.com> 1700000003 +0000\ndata 2\nx\n\ntag v1\nmark :3\nfrom :1\noriginal-oid bbbb\ntagger Old Name <old@example.com> 1700000002 +0000\ndata 3\nv1\n\ndone\n";

    fn plan() -> Plan {
        let jose = Identity::new("Jos\u{e9}", "jose@example.com");
        Plan {
            authors: HashSet::from(["aaaa".to_owned()]),
            committers: HashSet::new(),
            legacy: HashMap::from([("cccc".to_owned(), (jose.clone(), jose))]),
        }
    }

    #[test]
    fn rewrites_marked_people_and_leaves_messages() {
        let from = [Identity::new("Old Name", "old@example.com")];
        let to = Identity::new("New", "new@example.com");
        let out = rewrite_stream(STREAM, &plan(), &from, &to).unwrap();
        let text = String::from_utf8(out.output.clone()).unwrap();
        assert!(text.contains("author New <new@example.com> 1700000000 +0100\n"));
        assert!(text.contains("tagger New <new@example.com> 1700000002 +0000\n"));
        assert!(text.contains("committer Other <other@example.com> 1700000001 +0000\n"));
        // The message mentions the old identity and stays as it was.
        assert!(text.contains("data 34\nauthor Old Name <old@example.com>\n"));
        // A Latin-1 commit's names come out in UTF-8, as its message does.
        assert!(text.contains("author Jos\u{e9} <jose@example.com> 1700000003 +0000\n"));
        assert_eq!(out.lines_changed, 2);
        assert_eq!(
            out.originals,
            [
                ("aaaa".to_owned(), ":1".to_owned()),
                ("cccc".to_owned(), ":2".to_owned())
            ]
        );
        assert_eq!(
            people(&out.output).get("Old Name <old@example.com>"),
            Some(&1),
            "only the line in the message is left"
        );
    }

    #[test]
    fn a_tagger_must_match_exactly() {
        let to = Identity::new("New", "new@example.com");
        let none = Plan::default();
        for from in [
            Identity::new("Old Name", "else@example.com"),
            Identity::new("Someone", "old@example.com"),
            Identity::new("Old Name", "OLD@example.com"),
        ] {
            let out = rewrite_stream(STREAM, &none, &[from], &to).unwrap();
            assert_eq!(out.output, STREAM);
        }
    }
}
