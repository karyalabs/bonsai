//! Joining two histories: giving a first commit an earlier history as its
//! parent, as `git replace --graft` would, then writing that into the
//! commits themselves so it lasts and travels with a push.
//!
//! Only parents change. Every commit keeps its tree, author, committer and
//! message, so files on disk, the index and any checked-out branch stay as
//! they are. Signatures are dropped, since they no longer match.

use std::{collections::HashMap, ffi::OsString, fmt::Write as _, path::PathBuf};

use sha1::Digest as _;

use crate::{Error, Repository, Result};

/// What joining a first commit to an earlier history would change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinPlan {
    /// The first commit and the earlier history's tip, as full IDs.
    pub root: String,
    pub earlier: String,
    /// Commits that get a new ID: the first commit and everything built on
    /// it that a local branch (or a detached HEAD) reaches.
    pub commits: usize,
    /// Local branches that move, by short name.
    pub branches: Vec<String>,
    /// Whether a detached HEAD moves too.
    pub detached_head: bool,
    /// Rewritten commits whose signature is dropped.
    pub signed: usize,
    /// Tags and remote-tracking branches that stay on the old commits.
    pub left_behind: Vec<String>,
    /// Files that differ between the earlier tip and the first commit:
    /// that difference becomes the first commit's change.
    pub files_differ: usize,
}

/// The joined history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joined {
    pub commits: usize,
    pub branches: Vec<String>,
}

/// What a join rewrites: each commit with its parents (oldest first),
/// the branches that reach them, and a detached HEAD that does.
struct JoinScope {
    commits: Vec<Vec<String>>,
    /// Each branch's full name and the tip it had.
    branches: Vec<(String, String)>,
    head: Option<String>,
}

/// One commit's raw object, split into header lines (each with its
/// continuation lines) and the message.
struct RawCommit<'a> {
    headers: Vec<&'a [u8]>,
    message: &'a [u8],
}

fn split_commit(raw: &[u8]) -> RawCommit<'_> {
    let end = raw
        .windows(2)
        .position(|w| w == b"\n\n")
        .map_or(raw.len(), |n| n + 1);
    let (head, rest) = raw.split_at(end);
    let message = rest.strip_prefix(b"\n").unwrap_or(rest);
    let mut headers: Vec<&[u8]> = Vec::new();
    let mut start = 0;
    for (index, &byte) in head.iter().enumerate() {
        if byte == b'\n' {
            let next = head.get(index + 1);
            if next != Some(&b' ') {
                headers.push(&head[start..=index]);
                start = index + 1;
            }
        }
    }
    if start < head.len() {
        headers.push(&head[start..]);
    }
    RawCommit { headers, message }
}

fn is_signature(header: &[u8]) -> bool {
    header.starts_with(b"gpgsig ") || header.starts_with(b"gpgsig-sha256 ")
}

/// The commit with its parents replaced and any signature left out.
fn reparent(raw: &[u8], parents: &[&str]) -> (Vec<u8>, bool) {
    let commit = split_commit(raw);
    let mut out = Vec::with_capacity(raw.len());
    let mut signed = false;
    for header in &commit.headers {
        if header.starts_with(b"parent ") {
            continue;
        }
        if is_signature(header) {
            signed = true;
            continue;
        }
        out.extend_from_slice(header);
        if header.starts_with(b"tree ") {
            for parent in parents {
                out.extend_from_slice(b"parent ");
                out.extend_from_slice(parent.as_bytes());
                out.push(b'\n');
            }
        }
    }
    out.push(b'\n');
    out.extend_from_slice(commit.message);
    (out, signed)
}

fn object_id(format: &str, body: &[u8]) -> String {
    let header = format!("commit {}\0", body.len());
    let mut out = String::new();
    let bytes: Vec<u8> = if format == "sha256" {
        let mut hasher = sha2::Sha256::new();
        hasher.update(header.as_bytes());
        hasher.update(body);
        hasher.finalize().to_vec()
    } else {
        let mut hasher = sha1::Sha1::new();
        hasher.update(header.as_bytes());
        hasher.update(body);
        hasher.finalize().to_vec()
    };
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Reads raw commit objects with one `cat-file --batch`.
fn parse_batch(output: &[u8]) -> Result<HashMap<String, Vec<u8>>> {
    let mut objects = HashMap::new();
    let mut pos = 0;
    while pos < output.len() {
        let end = output[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|n| pos + n)
            .ok_or_else(|| Error::Parse("cut-off object list".into()))?;
        let line = String::from_utf8_lossy(&output[pos..end]).into_owned();
        let mut parts = line.split(' ');
        let (Some(oid), Some("commit"), Some(size)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::Parse(format!("unexpected object {line}")));
        };
        let size: usize = size
            .parse()
            .map_err(|_| Error::Parse(format!("unexpected object {line}")))?;
        let body = output
            .get(end + 1..end + 1 + size)
            .ok_or_else(|| Error::Parse("cut-off object".into()))?;
        objects.insert(oid.to_owned(), body.to_vec());
        pos = end + 1 + size + 1;
    }
    Ok(objects)
}

impl Repository {
    fn join_text(&self, args: &[&str]) -> Result<String> {
        let git = self.git();
        Ok(git
            .run(
                &git.command(args)
                    .cwd(self.root())
                    .env("GIT_NO_REPLACE_OBJECTS", "1"),
            )?
            .stdout_lossy()
            .trim()
            .to_owned())
    }

    /// Commits to rewrite (oldest first, each with its parents) and the
    /// refs that reach them.
    fn join_scope(&self, root: &str) -> Result<JoinScope> {
        let branches: Vec<(String, String)> = self
            .join_text(&[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "--contains",
                root,
                "refs/heads/",
            ])?
            .lines()
            .filter_map(|line| line.rsplit_once(' '))
            .map(|(name, oid)| (name.to_owned(), oid.to_owned()))
            .collect();
        let detached = self.join_text(&["symbolic-ref", "-q", "HEAD"]).is_err();
        let head = if detached {
            let head = self.join_text(&["rev-parse", "--verify", "-q", "HEAD"])?;
            let contains = self
                .join_text(&["merge-base", "--is-ancestor", root, &head])
                .is_ok();
            contains.then_some(head)
        } else {
            None
        };
        // Tips go in on stdin: there can be more than a command line holds.
        let mut tips = format!("^{root}\n");
        for (_, oid) in &branches {
            tips.push_str(oid);
            tips.push('\n');
        }
        if let Some(head) = &head {
            tips.push_str(head);
            tips.push('\n');
        }
        let mut commits = vec![vec![root.to_owned()]];
        if !branches.is_empty() || head.is_some() {
            let git = self.git();
            let listed = git.run(
                &git.command([
                    "rev-list",
                    "--topo-order",
                    "--reverse",
                    "--parents",
                    "--ancestry-path",
                    "--stdin",
                ])
                .cwd(self.root())
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .stdin(tips),
            )?;
            commits.extend(
                listed
                    .stdout_lossy()
                    .lines()
                    .map(|line| line.split(' ').map(str::to_owned).collect()),
            );
        }
        Ok(JoinScope {
            commits,
            branches,
            head,
        })
    }

    fn join_check(&self, root: &str, earlier: &str) -> Result<(String, String)> {
        let refuse = |message: &str| Err(Error::Refused(message.to_owned()));
        if root.starts_with('-') || earlier.starts_with('-') {
            return refuse("That isn't a commit.");
        }
        if self.in_progress().is_some() {
            return refuse("Finish or stop what's in progress first.");
        }
        if self.git_dir().join("info/grafts").exists() {
            return refuse(
                "This repository has old-style grafts (.git/info/grafts), which would be written in too. Remove them first.",
            );
        }
        if self.join_text(&["rev-parse", "--is-shallow-repository"])? == "true" {
            return refuse(
                "This repository only has part of its history. Get all of it first (Fetch More History).",
            );
        }
        let commit = |name: &str| {
            self.join_text(&["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")])
                .map_err(|_| Error::Refused(format!("{name} isn't a commit.")))
        };
        let root = commit(root)?;
        let earlier = commit(earlier)?;
        let parents = self.join_text(&["rev-list", "--parents", "-n", "1", &root])?;
        if parents.split(' ').count() > 1 {
            return refuse(
                "Only a first commit, one with no parent, can be joined to an earlier history.",
            );
        }
        if root == earlier
            || self
                .join_text(&["merge-base", "--is-ancestor", &root, &earlier])
                .is_ok()
        {
            return refuse("The earlier history already comes after this commit.");
        }
        Ok((root, earlier))
    }

    /// What [`Self::join_histories`] would do.
    ///
    /// # Errors
    /// When `root` isn't a first commit, `earlier` isn't a commit or comes
    /// after it, the repository is shallow, or an operation is in progress.
    pub fn join_plan(&self, root: &str, earlier: &str) -> Result<JoinPlan> {
        let (root, earlier) = self.join_check(root, earlier)?;
        let JoinScope {
            commits,
            branches,
            head,
        } = self.join_scope(&root)?;
        if branches.is_empty() && head.is_none() {
            return Err(Error::Refused(
                "No branch has this commit, so joining it would change nothing you'd see.".into(),
            ));
        }
        for (branch, _) in &branches {
            if let Some(place) = self.branch_in_use(branch)?
                && !place.starts_with("checked out")
            {
                let short = branch.trim_start_matches("refs/heads/");
                return Err(Error::Refused(format!(
                    "{short} is {place}. Finish that first."
                )));
            }
        }
        let oids: Vec<&str> = commits.iter().map(|c| c[0].as_str()).collect();
        let signed = self.join_signed(&oids)?;
        let left_behind = self
            .join_text(&[
                "for-each-ref",
                "--format=%(refname:short)",
                "--contains",
                &root,
                "refs/tags/",
                "refs/remotes/",
            ])?
            .lines()
            .filter(|name| !name.ends_with("/HEAD"))
            .map(str::to_owned)
            .collect();
        let files_differ = self
            .join_text(&[
                "diff-tree",
                "-r",
                "--name-only",
                "--no-renames",
                &earlier,
                &root,
            ])?
            .lines()
            .count();
        Ok(JoinPlan {
            root,
            earlier,
            commits: commits.len(),
            branches: branches
                .iter()
                .map(|(b, _)| b.trim_start_matches("refs/heads/").to_owned())
                .collect(),
            detached_head: head.is_some(),
            signed,
            left_behind,
            files_differ,
        })
    }

    fn join_signed(&self, oids: &[&str]) -> Result<usize> {
        let objects = self.join_read(oids)?;
        Ok(objects
            .values()
            .filter(|raw| split_commit(raw).headers.iter().any(|h| is_signature(h)))
            .count())
    }

    fn join_read(&self, oids: &[&str]) -> Result<HashMap<String, Vec<u8>>> {
        let mut input = String::new();
        for oid in oids {
            input.push_str(oid);
            input.push('\n');
        }
        let git = self.git();
        let output = git.run(
            &git.command(["cat-file", "--batch"])
                .cwd(self.root())
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .stdin(input),
        )?;
        parse_batch(&output.stdout)
    }

    /// Makes `earlier` the parent of `root`, a first commit, and rewrites
    /// every commit built on it that a local branch or a detached HEAD
    /// reaches, keeping trees, authors, committers and messages. Branches
    /// move only if they haven't moved since; tags and remote-tracking
    /// branches stay on the old commits.
    ///
    /// # Errors
    /// As [`Self::join_plan`], or when Git can't write the commits or a
    /// branch moved meanwhile.
    pub fn join_histories(&self, root: &str, earlier: &str) -> Result<Joined> {
        let plan = self.join_plan(root, earlier)?;
        let JoinScope {
            commits,
            branches,
            head,
        } = self.join_scope(&plan.root)?;
        let oids: Vec<&str> = commits.iter().map(|c| c[0].as_str()).collect();
        let objects = self.join_read(&oids)?;
        let format = self.join_text(&["rev-parse", "--show-object-format"])?;

        let mut new: HashMap<String, String> = HashMap::new();
        let mut bodies: Vec<(String, Vec<u8>)> = Vec::with_capacity(commits.len());
        for (index, commit) in commits.iter().enumerate() {
            let oid = &commit[0];
            let raw = objects
                .get(oid)
                .ok_or_else(|| Error::Parse(format!("commit {oid} couldn't be read")))?;
            let parents: Vec<&str> = if index == 0 {
                vec![plan.earlier.as_str()]
            } else {
                commit[1..]
                    .iter()
                    .map(|p| new.get(p).map_or(p.as_str(), String::as_str))
                    .collect()
            };
            let (body, _) = reparent(raw, &parents);
            let id = object_id(&format, &body);
            new.insert(oid.clone(), id.clone());
            bodies.push((id, body));
        }
        self.join_write(&bodies)?;

        let mut updates = String::new();
        let mut moved = Vec::new();
        // Against the tips the commits were read from: a branch that moved
        // since fails the whole transaction, so nothing is half joined.
        for (branch, old) in &branches {
            let to = new
                .get(old)
                .ok_or_else(|| Error::Parse(format!("{branch} wasn't rewritten")))?;
            let _ = writeln!(updates, "update {branch} {to} {old}");
            moved.push(branch.trim_start_matches("refs/heads/").to_owned());
        }
        if let Some(head) = &head
            && let Some(to) = new.get(head)
        {
            let _ = writeln!(updates, "option no-deref\nupdate HEAD {to} {head}");
        }
        let git = self.git();
        git.run(
            &git.command(["update-ref", "-m", "bonsai: join histories", "--stdin"])
                .cwd(self.root())
                .stdin(updates),
        )?;
        Ok(Joined {
            commits: bodies.len(),
            branches: moved,
        })
    }

    /// Writes the commits with one `hash-object` and confirms each got the
    /// ID worked out for it.
    fn join_write(&self, bodies: &[(String, Vec<u8>)]) -> Result<()> {
        let dir: PathBuf = self
            .git_dir()
            .join(format!("bonsai-join-{}", std::process::id()));
        let io = |source| Error::Io {
            path: dir.clone(),
            source,
        };
        std::fs::create_dir_all(&dir).map_err(io)?;
        let result = (|| {
            let mut paths = String::new();
            for (index, (_, body)) in bodies.iter().enumerate() {
                let path = dir.join(index.to_string());
                std::fs::write(&path, body).map_err(|source| Error::Io {
                    path: path.clone(),
                    source,
                })?;
                paths.push_str(&path.to_string_lossy());
                paths.push('\n');
            }
            let git = self.git();
            // Literally: Git 2.40+ refuses commits with fsck warnings, such
            // as odd dates from old importers, which the originals already
            // have. The IDs are checked below instead.
            let args: Vec<OsString> = [
                "hash-object",
                "-w",
                "-t",
                "commit",
                "--literally",
                "--stdin-paths",
            ]
            .iter()
            .map(OsString::from)
            .collect();
            let output = git.run(&git.command(args).cwd(self.root()).stdin(paths))?;
            let written = output.stdout_lossy();
            if written.lines().ne(bodies.iter().map(|(id, _)| id.as_str())) {
                return Err(Error::Parse(
                    "Git stored the joined commits under unexpected IDs".into(),
                ));
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{reparent, split_commit};

    #[test]
    fn replaces_parents_and_drops_the_signature() {
        let raw = b"tree t\nparent a\nparent b\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\ngpgsig -----BEGIN-----\n line\n -----END-----\nencoding latin1\n\nSubject\n\nBody\n";
        let (out, signed) = reparent(raw, &["x"]);
        assert!(signed);
        assert_eq!(
            out,
            b"tree t\nparent x\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\nencoding latin1\n\nSubject\n\nBody\n"
        );
        assert_eq!(split_commit(raw).headers.len(), 7);
    }

    #[test]
    fn keeps_an_empty_message() {
        let raw = b"tree t\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\n\n";
        let (out, _) = reparent(raw, &["p"]);
        assert_eq!(
            out,
            b"tree t\nparent p\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\n\n"
        );
    }
}
