//! Exporting a commit's files as an archive (`git archive`), without the
//! repository's history.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::Path;

use crate::{Error, Repository, Result};

/// The archive format `git archive` writes for a file name: `.zip`,
/// `.tar.gz` or `.tgz`, or `.tar`. Anything else is a ZIP.
#[must_use]
// The name is lowercased first.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn archive_format(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .map_or_default(|name| name.to_string_lossy().to_ascii_lowercase());
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        "tar.gz"
    } else if name.ends_with(".tar") {
        "tar"
    } else {
        "zip"
    }
}

/// A file and folder name for an archive of `rev`: the repository's folder
/// name and the revision, such as `orchard-v0.3.0`. Slashes in branch
/// names become dashes.
#[must_use]
pub fn archive_name(repository: &str, rev: &str) -> String {
    let rev: String = rev
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{repository}-{}", rev.trim_matches('-'))
}

impl Repository {
    /// Writes the files of `rev` to an archive at `path`, inside a folder
    /// named `prefix`. The format follows the file name, see
    /// [`archive_format`].
    pub fn archive(&self, rev: &str, path: &Path, prefix: &str) -> Result<()> {
        let git = self.git();
        let prefix = format!("--prefix={}/", prefix.trim_end_matches('/'));
        let format = format!("--format={}", archive_format(path));
        let output = format!("--output={}", path.display());
        git.run(
            &git.command([
                "archive",
                format.as_str(),
                prefix.as_str(),
                output.as_str(),
                rev,
                "--",
            ])
            .cwd(self.root()),
        )?;
        Ok(())
    }
}
impl Repository {
    /// Writes every local branch and tag, with all their history, to a
    /// single bundle file at `path`: a backup, or a way to move the
    /// repository without a server. Clone opens it like a URL. LFS file
    /// contents aren't included, only their pointers.
    ///
    /// # Errors
    /// When there are no commits yet, the repository is a shallow or
    /// partial clone (the bundle would miss history or file contents), or
    /// Git fails. A bundle that fails to verify is removed.
    pub fn save_bundle(&self, path: &Path) -> Result<()> {
        self.write_bundle(path, false).map(drop)
    }

    /// Like [`Self::save_bundle`], but only with the commits made since
    /// the last bundle Bonsai saved here: small enough to send often. The
    /// other side fetches it on top of the earlier bundles.
    ///
    /// # Errors
    /// As [`Self::save_bundle`]; also when no bundle was saved here yet,
    /// or nothing is new since.
    pub fn save_bundle_since_last(&self, path: &Path) -> Result<SavedBundle> {
        if !self.has_saved_bundle()? {
            return Err(Error::Refused(
                "No bundle was saved here yet. Save a full one first.".to_owned(),
            ));
        }
        self.write_bundle(path, true)
    }

    /// Whether Bonsai saved a bundle of this repository before, so one
    /// with only what's new can follow.
    ///
    /// # Errors
    /// When Git can't list refs.
    pub fn has_saved_bundle(&self) -> Result<bool> {
        let git = self.git();
        let output = git.run(
            &git.command(["for-each-ref", "--count=1", "--format=x", BUNDLED])
                .cwd(self.root()),
        )?;
        Ok(!output.stdout_lossy().trim().is_empty())
    }

    fn write_bundle(&self, path: &Path, since_last: bool) -> Result<SavedBundle> {
        if self.head_is_unborn()? {
            return Err(Error::Refused(
                "Nothing to save yet: make a first commit.".to_owned(),
            ));
        }
        if self.is_shallow()? {
            return Err(Error::Refused(
                "This repository has only recent history. Fetch the full history first, then save the bundle.".to_owned(),
            ));
        }
        if self.is_partial()? {
            return Err(Error::Refused(
                "This repository downloads file contents as needed, so a bundle would miss some. Clone it in full first.".to_owned(),
            ));
        }
        let git = self.git();
        // What the refs point at now, before the bundle is written: a ref
        // that moves meanwhile is then sent again, never skipped.
        let tips = self.local_tips()?;
        // HEAD lets a clone pick a branch to check out. Bundles keep HEAD as
        // a commit, so Git guesses among the branches at that commit.
        // Notes too, so the backup keeps them.
        let mut args: Vec<&OsStr> = vec![
            "bundle".as_ref(),
            "create".as_ref(),
            "--quiet".as_ref(),
            path.as_os_str(),
            "HEAD".as_ref(),
            "--branches".as_ref(),
            "--tags".as_ref(),
            "--glob=refs/notes/*".as_ref(),
        ];
        // Everything an earlier bundle had is left out: the other side has
        // it. Git also leaves out a ref that points at such a commit, so
        // those are named afterwards.
        let since = format!("--glob={BUNDLED}*");
        if since_last {
            args.extend([OsStr::new("--not"), OsStr::new(&since)]);
        }
        let created = git.run_unchecked(
            &git.command(args)
                .cwd(self.root())
                .env("LC_ALL", "C")
                .env("LANGUAGE", "C"),
        )?;
        if !created.status.success() {
            let said = String::from_utf8_lossy(&created.stderr);
            if since_last && said.contains("empty bundle") {
                let left = self.refs_left_out(&tips, &[])?;
                if left.is_empty() {
                    return Err(Error::Refused(
                        "Nothing is new since the last bundle.".to_owned(),
                    ));
                }
                // Said once: the next time, they count as known.
                self.record_sent_names(&left)?;
                return Err(Error::Refused(format!(
                    "No commits are new since the last bundle, but {} now point at commits it already had. A bundle of new commits can't carry those: save a full bundle instead.",
                    names(&short_names(&left))
                )));
            }
            // Git writes through a lock file, so a file it couldn't finish
            // leaves what was there before.
            return Err(Error::Failed {
                record: Box::new(created.record),
            });
        }
        let verified = git.run(
            &git.command([
                OsStr::new("bundle"),
                "verify".as_ref(),
                "--quiet".as_ref(),
                path.as_os_str(),
            ])
            .cwd(self.root()),
        );
        if let Err(error) = verified {
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
        let carried = self.bundle_heads(path)?;
        let mut saved = SavedBundle::default();
        // A full bundle starts the chain only when there is none yet: it
        // may be a backup the other side never gets, so it moves neither
        // what bundles of new commits build on nor what they warn about.
        if since_last || !self.has_saved_bundle()? {
            self.remember_bundled(&carried)?;
        }
        if since_last {
            let left = self.refs_left_out(&tips, &carried)?;
            self.record_sent_names(&left)?;
            saved.left_out = short_names(&left);
        }
        Ok(saved)
    }

    /// Every local branch, tag and notes ref, as `(oid, full name)`.
    fn local_tips(&self) -> Result<Vec<(String, String)>> {
        let git = self.git();
        let tips = git.run(
            &git.command([
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                "refs/heads/",
                "refs/tags/",
                "refs/notes/",
            ])
            .cwd(self.root()),
        )?;
        Ok(pairs(&tips.stdout_lossy()))
    }

    /// The refs a bundle file holds, as `(oid, full name)`.
    fn bundle_heads(&self, path: &Path) -> Result<Vec<(String, String)>> {
        let git = self.git();
        let heads = git.run(
            &git.command([
                OsStr::new("bundle"),
                "list-heads".as_ref(),
                path.as_os_str(),
            ])
            .cwd(self.root()),
        )?;
        Ok(pairs(&heads.stdout_lossy()))
    }

    /// Of `tips`, the ones that moved since bundles last carried them yet
    /// aren't among `carried`: Git left them out of a bundle of new
    /// commits because their commit was already sent.
    fn refs_left_out(
        &self,
        tips: &[(String, String)],
        carried: &[(String, String)],
    ) -> Result<Vec<(String, String)>> {
        let sent = self.bundled_refs()?;
        Ok(tips
            .iter()
            .filter(|(oid, name)| {
                sent.get(name).is_none_or(|was| was != oid)
                    && !carried.iter().any(|(_, held)| held == name)
            })
            .cloned()
            .collect())
    }

    /// The file that lists which ref was at which object when bundles
    /// carried it, shared by every worktree like the refs are.
    fn sent_file(&self) -> Result<std::path::PathBuf> {
        let git = self.git();
        let out = git.run(
            &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .cwd(self.root()),
        )?;
        Ok(Path::new(out.stdout_lossy().trim())
            .join("bonsai")
            .join("bundled-refs"))
    }

    /// The refs bundles saved here carried, by full name, each at the
    /// object it last carried.
    fn bundled_refs(&self) -> Result<HashMap<String, String>> {
        let file = self.sent_file()?;
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(Error::Io { path: file, source }),
        };
        Ok(pairs(&text)
            .into_iter()
            .map(|(oid, name)| (name, oid))
            .collect())
    }

    /// Adds `refs` to the file of what bundles carried, replacing it whole
    /// so a crash leaves the old one.
    fn record_sent_names(&self, refs: &[(String, String)]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut sent = self.bundled_refs()?;
        for (oid, name) in refs {
            sent.insert(name.clone(), oid.clone());
        }
        let mut lines: Vec<String> = sent
            .into_iter()
            .map(|(name, oid)| format!("{oid} {name}\n"))
            .collect();
        lines.sort();
        let file = self.sent_file()?;
        let write = |file: &Path| -> std::io::Result<()> {
            let parent = file.parent().unwrap_or(file);
            std::fs::create_dir_all(parent)?;
            let fresh = parent.join("bundled-refs.new");
            std::fs::write(&fresh, lines.concat())?;
            std::fs::rename(&fresh, file)
        };
        write(&file).map_err(|source| Error::Io { path: file, source })
    }

    /// Records what a bundle carried, so the next bundle can leave it out:
    /// its commits under `refs/bonsai/bundled/`, one ref per commit (names
    /// can't clash when a branch `a` gives way to `a/b`). What earlier
    /// bundles carried stays (the other side still has it, so a branch
    /// deleted here or moved back doesn't make the next bundle send it all
    /// again), except commits another recorded one already contains.
    fn remember_bundled(&self, carried: &[(String, String)]) -> Result<()> {
        let mut commits: Vec<String> = self.peel_to_commits(carried.iter().map(|(oid, _)| oid))?;
        let old = self.ref_oids(BUNDLED)?;
        commits.extend(old.iter().map(|(oid, _)| oid.clone()));
        commits.sort();
        commits.dedup();
        let keep = self.independent(&commits)?;
        let mut input = String::new();
        for (oid, name) in &old {
            if !keep.contains(oid) {
                let _ = writeln!(input, "delete {name} {oid}");
            }
        }
        for oid in &keep {
            if !old.iter().any(|(was, _)| was == oid) {
                let _ = writeln!(input, "update {BUNDLED}{oid} {oid}");
            }
        }
        if !input.is_empty() {
            self.update_refs(input)?;
        }
        self.record_sent_names(carried)
    }

    /// The commits `oids` are or point at, leaving out trees and blobs.
    fn peel_to_commits<'a>(&self, oids: impl Iterator<Item = &'a String>) -> Result<Vec<String>> {
        let git = self.git();
        let mut input = String::new();
        for oid in oids {
            let _ = writeln!(input, "{oid}^{{commit}}");
        }
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let out = git.run(
            &git.command(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
                .cwd(self.root())
                .stdin(input),
        )?;
        Ok(out
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.strip_suffix(" commit"))
            .map(str::to_owned)
            .collect())
    }

    /// Of `commits`, the ones no other of them contains.
    fn independent(&self, commits: &[String]) -> Result<Vec<String>> {
        if commits.len() < 2 {
            return Ok(commits.to_vec());
        }
        let git = self.git();
        let mut args = vec!["merge-base".to_owned(), "--independent".to_owned()];
        args.extend(commits.iter().cloned());
        let out = git.run(&git.command(args).cwd(self.root()))?;
        Ok(out.stdout_lossy().lines().map(str::to_owned).collect())
    }

    /// The refs under `prefix`, as `(oid, full name)`.
    fn ref_oids(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let git = self.git();
        let out = git.run(
            &git.command(["for-each-ref", "--format=%(objectname) %(refname)", prefix])
                .cwd(self.root()),
        )?;
        Ok(pairs(&out.stdout_lossy()))
    }

    fn update_refs(&self, input: String) -> Result<()> {
        let git = self.git();
        git.run(
            &git.command(["update-ref", "--stdin"])
                .cwd(self.root())
                .stdin(input),
        )?;
        Ok(())
    }
}

/// `oid name` lines as pairs.
fn pairs(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(oid, name)| (oid.to_owned(), name.to_owned()))
        .collect()
}

/// Branch and tag names as people know them: `main`, `v1.0`.
fn short_names(refs: &[(String, String)]) -> Vec<String> {
    refs.iter()
        .map(|(_, name)| {
            name.strip_prefix("refs/heads/")
                .or_else(|| name.strip_prefix("refs/tags/"))
                .unwrap_or(name)
                .to_owned()
        })
        .collect()
}

/// `a`, `a and b`, or `a, b and 3 more`, for a message.
fn names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
    }
}

impl Repository {
    /// Forgets what bundles were saved and fetched here, after a rewrite
    /// that must leave no old commit reachable: the next bundle then holds
    /// everything.
    pub(crate) fn forget_bundled(&self) -> Result<()> {
        let git = self.git();
        let old = git.run(
            &git.command([
                "for-each-ref",
                "--format=delete %(refname)",
                BUNDLED,
                FETCHED,
                INCOMING,
            ])
            .cwd(self.root()),
        )?;
        let input = old.stdout_lossy();
        if !input.trim().is_empty() {
            self.update_refs(input)?;
        }
        let file = self.sent_file()?;
        match std::fs::remove_file(&file) {
            Err(source) if source.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::Io { path: file, source })
            }
            _ => Ok(()),
        }
    }
}

/// Where Bonsai keeps the commits the bundles it saved carried.
const BUNDLED: &str = "refs/bonsai/bundled/";

/// Where Bonsai keeps every object the bundles it fetched pointed at,
/// one ref per object, so the commits a later bundle builds on stay here
/// whatever happens to the branches that brought them.
const FETCHED: &str = "refs/bonsai/fetched/";

/// Where a bundle's refs land while it's fetched, before they're kept
/// under [`FETCHED`].
const INCOMING: &str = "refs/bonsai/incoming/";

/// What saving a bundle of new commits left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedBundle {
    /// Branches and tags that moved to commits an earlier bundle had, so
    /// this one couldn't carry them. A full bundle does.
    pub left_out: Vec<String>,
}

impl SavedBundle {
    /// A line for the person, when something was left out.
    #[must_use]
    pub fn note(&self) -> Option<String> {
        (!self.left_out.is_empty()).then(|| {
            format!(
                "{} {} at commits an earlier bundle had, so this one doesn't carry {}. Save a full bundle to send {}.",
                names(&self.left_out),
                if self.left_out.len() == 1 { "points" } else { "point" },
                if self.left_out.len() == 1 { "it" } else { "them" },
                if self.left_out.len() == 1 { "it" } else { "those" }
            )
        })
    }
}

/// What fetching a bundle brought in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedBundle {
    /// The remote that stands for bundles here, such as `bundle`.
    pub remote: String,
    /// The bundle's branches, by name, now under that remote.
    pub branches: Vec<String>,
    /// The bundle's tags that are here with another target, or clash with
    /// a tag's name here, left as they are.
    pub kept_tags: Vec<String>,
}

impl FetchedBundle {
    /// A line for the person, when tags were kept as they are.
    #[must_use]
    pub fn note(&self) -> Option<String> {
        (!self.kept_tags.is_empty()).then(|| {
            format!(
                "{} {} {} here from the bundle's, so {} left as {} {}.",
                if self.kept_tags.len() == 1 {
                    "Tag"
                } else {
                    "Tags"
                },
                names(&self.kept_tags),
                if self.kept_tags.len() == 1 {
                    "differs"
                } else {
                    "differ"
                },
                if self.kept_tags.len() == 1 {
                    "it was"
                } else {
                    "they were"
                },
                if self.kept_tags.len() == 1 {
                    "it"
                } else {
                    "they"
                },
                if self.kept_tags.len() == 1 {
                    "is"
                } else {
                    "are"
                }
            )
        })
    }
}

impl Repository {
    /// Fetches a bundle file's branches and tags. Its branches arrive as
    /// `bundle/main` and so on, to merge or check out as usual; its tags
    /// arrive unless a different tag of that name is here. Every object
    /// it points at is also kept under `refs/bonsai/fetched/`, out of
    /// sight, so the commits a later bundle builds on stay here whatever
    /// happens to those branches.
    ///
    /// # Errors
    /// When the file isn't a bundle, it builds on commits this repository
    /// lacks, or the fetch fails.
    pub fn fetch_bundle(
        &self,
        path: &Path,
        progress: Option<crate::sync::Progress>,
        cancel: Option<crate::CancelToken>,
    ) -> Result<FetchedBundle> {
        let git = self.git();
        let path = std::fs::canonicalize(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let verify = git.run_unchecked(
            &git.command([OsStr::new("bundle"), "verify".as_ref(), path.as_os_str()])
                .cwd(self.root())
                .env("LC_ALL", "C")
                .env("LANGUAGE", "C"),
        )?;
        if !verify.status.success() {
            let said = String::from_utf8_lossy(&verify.stderr);
            return Err(
                if said.contains("Repository lacks these prerequisite commits")
                    || said.contains("Repository lacks prerequisite commit")
                {
                    Error::Refused("This bundle builds on commits this repository doesn't have yet. Fetch the earlier bundles first, oldest first, or ask for a full bundle.".to_owned())
                } else if !said.contains("bundle")
                    || said.contains("not a bundle")
                    || said.contains("does not look like")
                {
                    Error::Refused(format!("{file} isn't a bundle Git can read."))
                } else {
                    Error::Failed {
                        record: Box::new(verify.record),
                    }
                },
            );
        }
        let heads = self.bundle_heads(&path)?;
        let remote = self.bundle_remote(&path)?;
        let branches: Vec<String> = heads
            .iter()
            .filter_map(|(_, name)| name.strip_prefix("refs/heads/"))
            .map(str::to_owned)
            .collect();
        self.clear_for_bundle(&remote, &branches)?;
        let mut args: Vec<std::ffi::OsString> = vec![
            "fetch".into(),
            "--progress".into(),
            "--no-tags".into(),
            "--no-prune".into(),
            "--no-write-fetch-head".into(),
            "--".into(),
            remote.clone().into(),
            format!("+refs/heads/*:refs/remotes/{remote}/*").into(),
            format!("+refs/*:{INCOMING}refs/*").into(),
        ];
        if heads.iter().any(|(_, name)| name == "HEAD") {
            args.push(format!("+HEAD:{INCOMING}HEAD").into());
        }
        self.network(args, progress, cancel)?;
        self.keep_fetched()?;
        let kept_tags = self.add_bundle_tags(&heads);
        Ok(FetchedBundle {
            remote,
            branches,
            kept_tags,
        })
    }

    /// Makes room for a bundle's branches: empties the incoming refs, and
    /// removes `<remote>/a` when `a/b` arrives, or the other way round,
    /// since Git can't keep both.
    fn clear_for_bundle(&self, remote: &str, branches: &[String]) -> Result<()> {
        let prefix = format!("refs/remotes/{remote}/");
        let mut input = String::new();
        for (oid, name) in self.ref_oids(INCOMING)? {
            let _ = writeln!(input, "delete {name} {oid}");
        }
        for (oid, name) in self.ref_oids(&prefix)? {
            let Some(here) = name.strip_prefix(&prefix) else {
                continue;
            };
            let clashes = branches.iter().any(|branch| {
                branch.starts_with(&format!("{here}/")) || here.starts_with(&format!("{branch}/"))
            });
            if clashes {
                let _ = writeln!(input, "delete {name} {oid}");
            }
        }
        if input.is_empty() {
            return Ok(());
        }
        self.update_refs(input)
    }

    /// Keeps every object the fetched bundle pointed at under
    /// [`FETCHED`], one ref per object, and empties the incoming refs.
    fn keep_fetched(&self) -> Result<()> {
        let incoming = self.ref_oids(INCOMING)?;
        let kept = self.ref_oids(FETCHED)?;
        let mut input = String::new();
        let mut seen = HashSet::new();
        for (oid, name) in &incoming {
            let _ = writeln!(input, "delete {name} {oid}");
            if seen.insert(oid) && !kept.iter().any(|(was, _)| was == oid) {
                let _ = writeln!(input, "update {FETCHED}{oid} {oid}");
            }
        }
        if input.is_empty() {
            return Ok(());
        }
        self.update_refs(input)?;
        // Only the newest of the commits kept are needed: older ones are
        // in their history.
        let kept = self.ref_oids(FETCHED)?;
        let oids: Vec<String> = kept.iter().map(|(oid, _)| oid.clone()).collect();
        let commits = self.peel_to_commits(oids.iter())?;
        let commits: Vec<String> = commits
            .into_iter()
            .filter(|oid| oids.contains(oid))
            .collect();
        let newest = self.independent(&commits)?;
        let mut input = String::new();
        for (oid, name) in &kept {
            if commits.contains(oid) && !newest.contains(oid) {
                let _ = writeln!(input, "delete {name} {oid}");
            }
        }
        if input.is_empty() {
            return Ok(());
        }
        self.update_refs(input)
    }

    /// Adds the bundle's tags this repository lacks, one at a time, and
    /// returns the ones that stayed as they are: another tag of that name
    /// is here, or a name clash such as `v1` beside `v1/rc`.
    fn add_bundle_tags(&self, heads: &[(String, String)]) -> Vec<String> {
        let local: HashMap<String, String> = self
            .ref_oids("refs/tags/")
            .unwrap_or_default()
            .into_iter()
            .map(|(oid, name)| (name, oid))
            .collect();
        let mut kept = Vec::new();
        for (oid, name) in heads {
            let Some(tag) = name.strip_prefix("refs/tags/") else {
                continue;
            };
            match local.get(name) {
                Some(here) if here == oid => {}
                Some(_) => kept.push(tag.to_owned()),
                None => {
                    if self.update_refs(format!("create {name} {oid}\n")).is_err() {
                        kept.push(tag.to_owned());
                    }
                }
            }
        }
        kept
    }

    /// The remote that stands for bundle files here, pointed at `path`:
    /// the one Bonsai set up before, else a new `bundle` (or `bundle-2`
    /// and so on when that name is taken). Fetch All skips it and it never
    /// prunes or fetches tags by itself, so a bundle that's gone, or one
    /// with only new commits, takes nothing away.
    fn bundle_remote(&self, path: &Path) -> Result<String> {
        let git = self.git();
        let config = |args: &[&OsStr]| -> Result<()> {
            let mut full: Vec<&OsStr> = vec![OsStr::new("config"), OsStr::new("--local")];
            full.extend(args);
            git.run(&git.command(full).cwd(self.root()))?;
            Ok(())
        };
        let marked = git.run_unchecked(
            &git.command([
                "config",
                "--local",
                "--get-regexp",
                r"^remote\..*\.bonsaibundle$",
            ])
            .cwd(self.root()),
        )?;
        let remotes = git.run(&git.command(["remote"]).cwd(self.root()))?;
        let remotes = remotes.stdout_lossy();
        let mine = marked
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(_, value)| *value == "true")
            .filter_map(|(key, _)| key.strip_prefix("remote.")?.strip_suffix(".bonsaibundle"))
            .find(|name| remotes.lines().any(|remote| remote == *name))
            .map(str::to_owned);
        if let Some(name) = mine {
            git.run(
                &git.command([
                    OsStr::new("remote"),
                    "set-url".as_ref(),
                    "--".as_ref(),
                    name.as_ref(),
                    path.as_os_str(),
                ])
                .cwd(self.root()),
            )?;
            return Ok(name);
        }
        let taken = |name: &str| remotes.lines().any(|remote| remote == name);
        let name = if taken("bundle") {
            (2..=remotes.lines().count() + 2)
                .map(|n| format!("bundle-{n}"))
                .find(|name| !taken(name))
                .unwrap_or_default()
        } else {
            "bundle".to_owned()
        };
        git.run(
            &git.command([
                OsStr::new("remote"),
                "add".as_ref(),
                "--no-tags".as_ref(),
                "--".as_ref(),
                name.as_ref(),
                path.as_os_str(),
            ])
            .cwd(self.root()),
        )?;
        let key = |what: &str| format!("remote.{name}.{what}");
        let marked = [
            ("bonsaiBundle", "true"),
            ("skipFetchAll", "true"),
            ("prune", "false"),
            ("pruneTags", "false"),
        ]
        .into_iter()
        .try_for_each(|(what, value)| config(&[OsStr::new(&key(what)), OsStr::new(value)]));
        if let Err(error) = marked {
            // Half set up, Fetch All would try it: take it away again.
            let _ = git.run(
                &git.command(["remote", "remove", "--", &name])
                    .cwd(self.root()),
            );
            return Err(error);
        }
        Ok(name)
    }
}
