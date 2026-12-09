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

    /// How many commits wrote the lines, counting a commit that gave lines
    /// from several files once, and leaving out uncommitted lines.
    #[must_use]
    pub fn commit_count(&self) -> usize {
        let mut oids: Vec<&Oid> = self
            .commits
            .iter()
            .filter(|commit| !commit.is_uncommitted())
            .map(|commit| &commit.oid)
            .collect();
        oids.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        oids.dedup();
        oids.len()
    }

    /// Whether line `index` starts a run of lines from one commit: lines
    /// that sat together in it, so a run never spans lines from two places,
    /// as moved code can.
    #[must_use]
    pub fn starts_run(&self, index: usize) -> bool {
        index == 0
            || self
                .lines
                .get(index)
                .zip(self.lines.get(index - 1))
                .is_some_and(|(line, before)| {
                    line.commit != before.commit || line.original_line != before.original_line + 1
                })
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
    // Git prints a commit's details once. With moves and copies followed,
    // one commit can give lines from several files: Git then names the
    // file (and the commit before it) for every run, and each file is its
    // own entry here. A run that names no file is from the commit's only one.
    let mut details: HashMap<String, BlameCommit> = HashMap::new();
    let mut index_of: HashMap<(String, String), usize> = HashMap::new();
    let mut last_of: HashMap<String, usize> = HashMap::new();
    // The run being read: its commit, the line's number there, and the
    // commit before it, until its `filename` line names the entry.
    let mut header: Option<(String, u32, Option<Previous>)> = None;
    let mut current: Option<(usize, u32)> = None;
    for line in text.split('\n') {
        if let Some(content) = line.strip_prefix('\t') {
            let (commit, original_line) = current
                .or_else(|| {
                    let (oid, original_line, _) = header.as_ref()?;
                    Some((*last_of.get(oid)?, *original_line))
                })
                .ok_or_else(|| "a line with no header".to_owned())?;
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
            details
                .entry(key.to_owned())
                .or_insert_with(|| BlameCommit {
                    oid: Oid::new(key),
                    author_name: String::new(),
                    author_email: String::new(),
                    author_time: 0,
                    summary: String::new(),
                    boundary: false,
                    previous: None,
                    path: std::path::PathBuf::new(),
                });
            header = Some((key.to_owned(), original_line, None));
            current = None;
            continue;
        }
        let Some((oid, original_line, previous)) = &mut header else {
            continue;
        };
        if key == "filename" {
            let commit = *index_of
                .entry((oid.clone(), value.to_owned()))
                .or_insert_with(|| {
                    let mut commit = details[oid.as_str()].clone();
                    commit.path = crate::patch::unquote(value).into();
                    commit.previous = previous.take();
                    blame.commits.push(commit);
                    blame.commits.len() - 1
                });
            last_of.insert(oid.clone(), commit);
            current = Some((commit, *original_line));
            continue;
        }
        if key == "previous" {
            *previous = value
                .split_once(' ')
                .map(|(oid, path)| (Oid::new(oid), crate::patch::unquote(path).into()));
            continue;
        }
        let Some(commit) = details.get_mut(oid.as_str()) else {
            continue;
        };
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
            _ => {}
        }
    }
    Ok(blame)
}

/// The commit before a blamed one and the file's path there.
type Previous = (Oid, std::path::PathBuf);

/// How far blame looks for where a line came from when it was moved or
/// copied rather than written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BlameMoves {
    /// Credit the commit that put the line where it is now (Git's default).
    #[default]
    Off,
    /// Look past lines moved or copied within the file (`-M`).
    WithinFile,
    /// Also look in the other files of the commit, and of the commit that
    /// created the file (`-C -C`), so code split out of another file keeps
    /// its author.
    AcrossFiles,
}

impl BlameMoves {
    /// A stable name, for settings and toggles.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WithinFile => "file",
            Self::AcrossFiles => "files",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Self {
        match key {
            "file" => Self::WithinFile,
            "files" => Self::AcrossFiles,
            _ => Self::Off,
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Off => &[],
            Self::WithinFile => &["-M"],
            Self::AcrossFiles => &["-C", "-C"],
        }
    }
}

impl Repository {
    /// Blames `path` as `rev` has it, or as the work tree has it when `rev`
    /// is `None` (uncommitted lines then have an all-zero commit).
    ///
    /// # Errors
    /// When Git fails, for example because `rev` has no such file.
    pub fn blame(&self, path: &Path, rev: Option<&str>) -> Result<Blame> {
        self.blame_following(path, rev, BlameMoves::Off)
    }

    /// Blames `path` like [`Repository::blame`], looking past lines that
    /// were moved or copied as far as `moves` says.
    ///
    /// # Errors
    /// When Git fails, for example because `rev` has no such file.
    pub fn blame_following(
        &self,
        path: &Path,
        rev: Option<&str>,
        moves: BlameMoves,
    ) -> Result<Blame> {
        let mut args = vec!["blame".to_owned(), "--porcelain".to_owned()];
        args.extend(moves.args().iter().map(|&arg| arg.to_owned()));
        // Git reads `blame.ignoreRevsFile` itself; the conventional file
        // GitHub and GitLab honour is used when that isn't set.
        let configured = self.configured_ignore_revs_files();
        let configured_none = configured.is_empty();
        let files: Vec<String> = if configured.is_empty() {
            vec![IGNORE_REVS_FILE.to_owned()]
        } else {
            // Git reads these itself and stops with "could not open object
            // name list" when one is missing, as after switching to a branch
            // without it; nothing on the command line clears them.
            if let Some(missing) = configured
                .iter()
                .find(|file| !self.root().join(file).is_file())
            {
                return Err(crate::Error::Refused(format!(
                    "Blame can't run: the blame.ignoreRevsFile setting names {missing}, which isn't in this checkout. Create the file, or remove the setting."
                )));
            }
            configured
        };
        let mut ignored_revs = 0;
        for file in files {
            let full = self.root().join(&file);
            if !full.is_file() {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&full) {
                ignored_revs += count_ignored_revs(&text);
            }
            if configured_none {
                args.push("--ignore-revs-file".to_owned());
                args.push(file);
            }
        }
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

    /// The files `blame.ignoreRevsFile` names, as Git reads them: every
    /// value after the last empty one, which clears the list.
    fn configured_ignore_revs_files(&self) -> Vec<String> {
        let Some(output) = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--path", "--get-all", "blame.ignoreRevsFile"])
                    .cwd(self.root()),
            )
            .ok()
            .filter(|output| output.status.success())
        else {
            return Vec::new();
        };
        let text = output.stdout_lossy();
        let values: Vec<&str> = text.lines().map(str::trim).collect();
        let start = values
            .iter()
            .rposition(|value| value.is_empty())
            .map_or(0, |i| i + 1);
        values[start..]
            .iter()
            .map(|&value| value.to_owned())
            .collect()
    }

    /// The file [`Repository::skip_in_blame`] adds to, relative to the work
    /// tree: the one `blame.ignoreRevsFile` names, or
    /// [`IGNORE_REVS_FILE`] at the root, which GitHub and GitLab read.
    ///
    /// # Errors
    /// When `blame.ignoreRevsFile` names a file outside the work tree.
    pub fn ignore_revs_path(&self) -> Result<std::path::PathBuf> {
        let Some(configured) = self.configured_ignore_revs_files().pop() else {
            return Ok(IGNORE_REVS_FILE.into());
        };
        let path = Path::new(&configured);
        let relative = if path.is_absolute() {
            let root = self
                .root()
                .canonicalize()
                .unwrap_or_else(|_| self.root().to_owned());
            let parent = path.parent().and_then(|parent| parent.canonicalize().ok());
            parent
                .and_then(|parent| {
                    parent
                        .strip_prefix(&root)
                        .ok()
                        .map(|inside| inside.join(path.file_name().unwrap_or_default()))
                })
                .ok_or_else(|| {
                    crate::Error::Refused(format!(
                        "blame.ignoreRevsFile names {configured}, outside this repository. Add the commit there yourself."
                    ))
                })?
        } else {
            path.to_owned()
        };
        if relative.components().any(|part| {
            !matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return Err(crate::Error::Refused(format!(
                "blame.ignoreRevsFile names {configured}, outside this repository. Add the commit there yourself."
            )));
        }
        Ok(relative)
    }

    /// Adds `commit` to the commits blame looks past (see
    /// [`Repository::ignore_revs_path`]), with its summary as a comment
    /// above it, as GitHub's docs show. Returns `false` when it was
    /// already listed.
    ///
    /// Only commits a remote has can be added: the file lists exact
    /// commit ids, and a commit that is only here may still be rewritten.
    ///
    /// # Errors
    /// When `commit` isn't a commit, isn't on any remote branch while the
    /// repository has remotes, or the file can't be written.
    pub fn skip_in_blame(&self, commit: &str) -> Result<bool> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "-1",
                    "--format=%H%x00%s",
                    &format!("{commit}^{{commit}}"),
                    "--",
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let (oid, summary) = text
            .trim_end()
            .split_once('\0')
            .ok_or_else(|| crate::Error::Parse(text.clone()))?;
        // Only when there are remote branches to compare with: a repository
        // that was never pushed or fetched has nothing to rewrite against.
        let remote_refs = self.git().run(
            &self
                .git()
                .command(["for-each-ref", "--count=1", "--format=x", "refs/remotes"])
                .cwd(self.root()),
        )?;
        if !remote_refs.stdout_lossy().trim().is_empty() {
            let only_here = self.git().run(
                &self
                    .git()
                    .command(["rev-list", "-1", oid, "--not", "--remotes"])
                    .cwd(self.root()),
            )?;
            if !only_here.stdout_lossy().trim().is_empty() {
                return Err(crate::Error::Refused(
                    "Push this commit first. Blame skips commits by their exact id, and a commit that hasn't been pushed may still be rewritten and get a new one.".into(),
                ));
            }
        }
        let relative = self.ignore_revs_path()?;
        let path = self.root().join(&relative);
        if path
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return Err(crate::Error::Refused(format!(
                "{} is a link. Add the commit to the file it points to yourself.",
                relative.display()
            )));
        }
        let existing = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(crate::Error::Io { path, source }),
        };
        // Git reads only full ids from the file, so only those count.
        let listed = existing.lines().any(|line| {
            line.split('#')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case(oid)
        });
        if listed {
            return Ok(false);
        }
        let newline = if existing.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut text = existing;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push_str(newline);
        }
        if !text.is_empty() && !text.ends_with(&format!("{newline}{newline}")) {
            text.push_str(newline);
        }
        let summary: String = summary.chars().filter(|c| !c.is_control()).collect();
        text.push_str("# ");
        text.push_str(&summary);
        text.push_str(newline);
        text.push_str(oid);
        text.push_str(newline);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| crate::Error::Io {
                path: parent.to_owned(),
                source,
            })?;
        }
        std::fs::write(&path, text).map_err(|source| crate::Error::Io { path, source })?;
        Ok(true)
    }
}

/// What became of a line of an older version of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineFate {
    /// The current commit still has it, at this line (from 1).
    StillThere { line: u32 },
    /// This commit removed or rewrote it; `last` is the last commit that
    /// had it.
    RemovedIn {
        commit: Oid,
        summary: String,
        last: Oid,
    },
}

impl Repository {
    /// Follows line `line` (from 1) of `path` as `rev` has it forward to
    /// the current commit with `git blame --reverse`, to find the commit
    /// that removed or rewrote it.
    ///
    /// # Errors
    /// When Git fails, for example because `rev` isn't an ancestor of the
    /// current commit or has no such line.
    pub fn line_fate(&self, path: &Path, rev: &str, line: u32) -> Result<LineFate> {
        if rev.starts_with('-') {
            return Err(crate::Error::Refused(format!("{rev} isn't a commit.")));
        }
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let text =
            |args: &[&str]| -> Result<String> { Ok(run(args)?.stdout_lossy().trim().to_owned()) };
        let head = text(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        let start = text(&["rev-parse", "--verify", &format!("{rev}^{{commit}}")])?;
        let ancestor = git.run_unchecked(
            &git.command(["merge-base", "--is-ancestor", &start, &head])
                .cwd(self.root()),
        )?;
        if !ancestor.status.success() {
            return Err(crate::Error::Refused(
                "This version isn't in the current branch's history, so Bonsai can't follow its lines forward.".into(),
            ));
        }
        let range = format!("{line},{line}");
        let output = run(&[
            "blame",
            "--porcelain",
            "--reverse",
            &format!("{start}..{head}"),
            "-L",
            &range,
            "--",
            &path.to_string_lossy(),
        ])?
        .stdout_lossy();
        let mut header = output.lines().next().unwrap_or_default().split(' ');
        let (Some(last), Some(at)) = (header.next(), header.next()) else {
            return Err(crate::Error::Parse(format!(
                "unexpected blame output: {output}"
            )));
        };
        if last == head {
            return Ok(LineFate::StillThere {
                line: at.parse().unwrap_or(line),
            });
        }
        // The commit after the last one with the line: a child of it on
        // the way to the current commit, the one that changed the file.
        let listed = text(&[
            "rev-list",
            "--parents",
            "--ancestry-path",
            "--reverse",
            &format!("{last}..{head}"),
        ])?;
        let children: Vec<&str> = listed
            .lines()
            .filter_map(|row| {
                let mut ids = row.split(' ');
                let child = ids.next()?;
                ids.any(|parent| parent == last).then_some(child)
            })
            .collect();
        let path_arg = path.to_string_lossy();
        let commit = children
            .iter()
            .find(|child| {
                git.run_unchecked(
                    &git.command(["diff", "--quiet", last, child, "--", &path_arg])
                        .cwd(self.root()),
                )
                .is_ok_and(|diff| diff.status.code() == Some(1))
            })
            .or(children.first())
            .ok_or_else(|| {
                crate::Error::Refused(
                    "Bonsai couldn't find the commit after the line's last one.".into(),
                )
            })?
            .to_string();
        let summary = text(&["log", "-1", "--format=%s", &commit])?;
        Ok(LineFate::RemovedIn {
            commit: Oid::new(&commit),
            summary,
            last: Oid::new(last),
        })
    }
}
