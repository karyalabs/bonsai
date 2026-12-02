//! `git blame`: which commit last changed each line of a file.

use std::{collections::HashMap, path::Path};

use crate::{Oid, Repository, Result};

/// A commit that last changed at least one line of the blamed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameCommit {
    pub oid: Oid,
    pub author_name: String,
    pub author_email: String,
    /// Seconds since the Unix epoch.
    pub author_time: i64,
    pub summary: String,
    /// The line is older than the history Git looked at (a shallow clone's
    /// boundary).
    pub boundary: bool,
    /// The commit before this one and the file's path there, which is
    /// where to blame next to see what the lines were before this commit.
    /// `None` for a commit that added the file, or a boundary.
    pub previous: Option<(Oid, std::path::PathBuf)>,
    /// The file's path in this commit, which differs from the blamed path
    /// when the file was renamed since.
    pub path: std::path::PathBuf,
}

impl BlameCommit {
    /// Lines changed in the work tree or index have no commit yet.
    #[must_use]
    pub fn is_uncommitted(&self) -> bool {
        self.oid.as_str().bytes().all(|b| b == b'0')
    }
}

/// One line of the file and the commit that last changed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    /// Index into [`Blame::commits`].
    pub commit: usize,
    /// The line's number in that commit's version of the file, from 1.
    pub original_line: u32,
    pub text: String,
}

/// Every line of a file with the commit that last changed it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    pub lines: Vec<BlameLine>,
    /// How many commits the repository asks blame to look past, such as
    /// formatting changes listed in `.git-blame-ignore-revs`.
    pub ignored_revs: usize,
}

/// The file GitHub and GitLab read commits to skip in blame from.
pub const IGNORE_REVS_FILE: &str = ".git-blame-ignore-revs";

/// How many commit ids an ignore-revs file lists, skipping comments.
#[must_use]
pub fn count_ignored_revs(text: &str) -> usize {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| line.len() >= 7 && line.chars().all(|c| c.is_ascii_hexdigit()))
        .count()
}

impl Blame {
    /// The commit that last changed line `index` (from 0).
    #[must_use]
    pub fn commit_of(&self, index: usize) -> Option<&BlameCommit> {
        self.lines.get(index).map(|line| &self.commits[line.commit])
    }

    /// Whether line `index` starts a run of lines from one commit.
    #[must_use]
    pub fn starts_run(&self, index: usize) -> bool {
        index == 0
            || self
                .lines
                .get(index)
                .zip(self.lines.get(index - 1))
                .is_some_and(|(line, before)| line.commit != before.commit)
    }

    /// Author times of the oldest and newest commits, for shading by age.
    #[must_use]
    pub fn time_range(&self) -> (i64, i64) {
        let times = self
            .commits
            .iter()
            .filter(|c| !c.is_uncommitted())
            .map(|c| c.author_time);
        let (min, max) = times.fold((i64::MAX, i64::MIN), |(lo, hi), t| (lo.min(t), hi.max(t)));
        if min > max { (0, 0) } else { (min, max) }
    }
}

/// Parses `git blame --porcelain`.
///
/// # Errors
/// When a line is not in the porcelain format.
pub fn parse_porcelain(text: &str) -> std::result::Result<Blame, String> {
    let mut blame = Blame::default();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    let mut current: Option<(usize, u32)> = None;
    for line in text.split('\n') {
        if let Some(content) = line.strip_prefix('\t') {
            let (commit, original_line) =
                current.ok_or_else(|| "a line with no header".to_owned())?;
            blame.lines.push(BlameLine {
                commit,
                original_line,
                text: content.to_owned(),
            });
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            let original_line = value
                .split(' ')
                .next()
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| format!("bad header: {line}"))?;
            let commit = *index_of.entry(key.to_owned()).or_insert_with(|| {
                blame.commits.push(BlameCommit {
                    oid: Oid::new(key),
                    author_name: String::new(),
                    author_email: String::new(),
                    author_time: 0,
                    summary: String::new(),
                    boundary: false,
                    previous: None,
                    path: std::path::PathBuf::new(),
                });
                blame.commits.len() - 1
            });
            current = Some((commit, original_line));
            continue;
        }
        let Some((commit, _)) = current else { continue };
        let commit = &mut blame.commits[commit];
        match key {
            "author" => value.clone_into(&mut commit.author_name),
            "author-mail" => {
                value
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .clone_into(&mut commit.author_email);
            }
            "author-time" => commit.author_time = value.parse().unwrap_or(0),
            "summary" => value.clone_into(&mut commit.summary),
            "boundary" => commit.boundary = true,
            "filename" if commit.path.as_os_str().is_empty() => {
                commit.path = crate::patch::unquote(value).into();
            }
            "previous" => {
                commit.previous = value
                    .split_once(' ')
                    .map(|(oid, path)| (Oid::new(oid), crate::patch::unquote(path).into()));
            }
            _ => {}
        }
    }
    Ok(blame)
}

impl Repository {
    /// Blames `path` as `rev` has it, or as the work tree has it when `rev`
    /// is `None` (uncommitted lines then have an all-zero commit).
    ///
    /// # Errors
    /// When Git fails, for example because `rev` has no such file.
    pub fn blame(&self, path: &Path, rev: Option<&str>) -> Result<Blame> {
        let mut args = vec!["blame".to_owned(), "--porcelain".to_owned()];
        // Git reads `blame.ignoreRevsFile` itself; the conventional file
        // GitHub and GitLab honour is used when that isn't set.
        let configured = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--path", "--get", "blame.ignoreRevsFile"])
                    .cwd(self.root()),
            )
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout_lossy().trim().to_owned())
            .filter(|path| !path.is_empty());
        let ignore_file = if let Some(path) = &configured {
            Some(self.root().join(path))
        } else {
            let conventional = self.root().join(IGNORE_REVS_FILE);
            conventional.is_file().then(|| {
                args.push("--ignore-revs-file".to_owned());
                args.push(IGNORE_REVS_FILE.to_owned());
                conventional
            })
        };
        let ignored_revs = ignore_file
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map_or(0, |text| count_ignored_revs(&text));
        if let Some(rev) = rev {
            args.push(rev.to_owned());
        }
        args.push("--".to_owned());
        args.push(path.to_string_lossy().into_owned());
        let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
        let mut blame = parse_porcelain(&output.stdout_lossy()).map_err(crate::Error::Parse)?;
        blame.ignored_revs = ignored_revs;
        Ok(blame)
    }
}
