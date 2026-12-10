//! Paged history for the History view.

use crate::{Error, Oid, Repository, Result};

/// Which commits the history walks from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogScope {
    /// Every branch, remote branch and tag, plus HEAD.
    All,
    /// HEAD only.
    Head,
    /// These refs or revisions.
    Refs(Vec<String>),
    /// Like [`LogScope::All`], leaving out these branches and tags (full
    /// ref names). Their commits still show when other refs reach them.
    AllExcept(Vec<String>),
}

/// Narrows a log to matching commits. Empty fields match everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogFilter {
    /// Revisions the history walks from besides its scope's, such as a
    /// pull request's head kept at a hidden ref. Not with `function` or
    /// `lines`, which follow one revision.
    pub also: Vec<String>,
    /// Words in the commit message, ignoring case.
    pub message: Option<String>,
    /// Part of the author's name or email, ignoring case.
    pub author: Option<String>,
    /// Commits committed by someone whose name or email contains this,
    /// such as whoever rebased or applied them.
    pub committer: Option<String>,
    /// Leaves out merge commits.
    pub no_merges: bool,
    /// Commits that touched this path (a file or folder).
    pub path: Option<std::path::PathBuf>,
    /// Commits that add or remove this exact text in a file (Git's
    /// pickaxe, `-S`): where a line of code came from or went.
    pub code: Option<String>,
    /// Commits whose added or removed lines match this extended regular
    /// expression (`-G`): unlike `code`, also edits that keep the count of
    /// matches, such as a changed argument on a line that mentions it.
    pub changed: Option<String>,
    /// Commits that changed these lines of a file, following them back
    /// through edits and moves (`git log -L`).
    pub lines: Option<LineRange>,
    /// Commits that changed a function of a file, the way `git log
    /// -L:<funcname>:<file>` follows it.
    pub function: Option<FunctionLines>,
    /// Commits on either side of the merge, rebase, cherry-pick or revert
    /// in progress that changed this file since the sides split: why it
    /// conflicts. Each comes with its [`CommitInfo::side`].
    pub conflict: Option<std::path::PathBuf>,
    /// Follow only each merge's first parent: the branch's own line, with
    /// each merged branch as its one merge commit.
    pub first_parent: bool,
    /// Commits made on or after this date, in any form Git reads, such as
    /// `2026-01-31` or `2 weeks ago`.
    pub since: Option<String>,
    /// Commits made on or before this date.
    pub until: Option<String>,
    /// Only commits a branch, tag or other ref points at, joined to the
    /// nearest such commit before them: a release-level outline of the
    /// history (`--simplify-by-decoration`).
    pub decorated_only: bool,
    /// Commits that add or remove this exact object, a file version (blob)
    /// or folder (tree), by ID, wherever it is (`--find-object`).
    pub object: Option<String>,
}

/// Whether `text` reads as a full or abbreviated object ID.
fn is_object_id(text: &str) -> bool {
    ((4..=40).contains(&text.len()) || text.len() == 64)
        && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// Whether `filter` asks for only decorated commits, which it can't
/// combine with following a path or lines.
fn outlines(filter: &LogFilter) -> bool {
    filter.decorated_only
        && filter.path.is_none()
        && filter.lines.is_none()
        && filter.function.is_none()
        && filter.conflict.is_none()
        && filter.object.is_none()
}

/// Lines `start` to `end` (from 1, inclusive) of `path` as `revision` has
/// them, or as HEAD has them when `revision` is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineRange {
    pub path: std::path::PathBuf,
    pub start: u32,
    pub end: u32,
    pub revision: Option<String>,
}

/// A function of `path`, as `revision` (or HEAD) has it, where Git's
/// rules for the file's language (its `diff` attribute) say functions
/// start and end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionLines {
    pub path: std::path::PathBuf,
    pub at: FunctionAt,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FunctionAt {
    /// The function around this line, from 1.
    Line(u32),
    /// The first function whose first line has this text, such as its name.
    Name(String),
}

/// `text` as a basic regular expression matching it literally.
fn literal_bre(text: &str) -> String {
    let mut pattern = String::new();
    for ch in text.chars() {
        if matches!(ch, '.' | '[' | ']' | '*' | '^' | '$' | '\\') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

/// `text` as a `-L:<funcname>:` expression matching it literally. A `:`
/// would end the expression, so any character stands for it.
fn literal_funcname(text: &str) -> String {
    literal_bre(text).replace(':', ".")
}

/// One numbered line of `git grep -h -n -W` output: its number, its mark
/// (`:` a match, `=` a function's first line, `-` context), and whether
/// it follows the line before it with none skipped.
fn grep_records(output: &str) -> Vec<(u32, u8, bool)> {
    let mut records: Vec<(u32, u8, bool)> = Vec::new();
    let mut after_break = true;
    for record in output.lines() {
        let digits = record.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(number) = record[..digits].parse::<u32>() else {
            after_break = true;
            continue;
        };
        let follows = !after_break && records.last().is_some_and(|(n, _, _)| *n + 1 == number);
        let mark = record.as_bytes().get(digits).copied().unwrap_or(b'-');
        records.push((number, mark, follows));
        after_break = false;
    }
    records
}

/// From `git grep -h -n -W` output for lines exactly like `line`, the
/// function holding it, as `git log -L:<funcname>:` draws it: from its
/// first line to the line before the next function's. `is_header` says
/// `line` is itself a function's first line, which Git prints as a match
/// rather than with `=`.
fn block_around(output: &str, line: u32, is_header: bool) -> Option<(u32, u32)> {
    let records = grep_records(output);
    let at = records.iter().position(|(n, _, _)| *n == line)?;
    let start = if is_header {
        line
    } else {
        // Back to the nearest first line Git marked, or the start of
        // what it printed, the top of the file.
        let mut index = at;
        loop {
            let (number, mark, follows) = records[index];
            if mark == b'=' || !follows {
                break number;
            }
            index -= 1;
        }
    };
    let mut end = line;
    for &(number, mark, follows) in &records[at + 1..] {
        // Lines exactly like `line` are other functions' first lines too
        // when it is one.
        if !follows || mark == b'=' || (is_header && mark == b':') {
            break;
        }
        end = number;
    }
    Some((start, end))
}

impl LogFilter {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.also.is_empty()
            && self.message.is_none()
            && self.author.is_none()
            && self.committer.is_none()
            && !self.no_merges
            && self.path.is_none()
            && self.code.is_none()
            && self.changed.is_none()
            && self.lines.is_none()
            && self.function.is_none()
            && self.conflict.is_none()
            && !self.first_parent
            && self.since.is_none()
            && self.until.is_none()
            && !self.decorated_only
            && self.object.is_none()
    }
}

/// A commit's full details, for the History view's detail pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDetails {
    pub oid: Oid,
    pub parents: Vec<Oid>,
    pub author_name: String,
    pub author_email: String,
    pub author_time: i64,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_time: i64,
    /// The whole message, summary and body.
    pub message: String,
    pub signature: SignatureStatus,
    /// Its note (`git notes`), if it has one.
    pub notes: Option<String>,
}

/// What Git says about a commit's signature (`%G?`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureStatus {
    Unsigned,
    Good,
    /// Good, but the key isn't trusted or is expired or revoked.
    GoodUntrusted,
    Bad,
    /// Signed, but Git could not check it, such as a missing key.
    Unknown,
}

impl SignatureStatus {
    fn parse(code: &str) -> Self {
        match code.trim() {
            "G" => Self::Good,
            "U" | "X" | "Y" | "R" => Self::GoodUntrusted,
            "B" => Self::Bad,
            "E" => Self::Unknown,
            _ => Self::Unsigned,
        }
    }
}

/// What a history row shows about a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitInfo {
    pub oid: Oid,
    /// The commit's real parents.
    pub parents: Vec<Oid>,
    /// The parents to draw when the history skips commits
    /// ([`LogFilter::decorated_only`]): the nearest listed ancestors.
    /// `None` when they are the real ones.
    pub graph_parents: Option<Vec<Oid>>,
    pub author_name: String,
    pub author_email: String,
    /// Seconds since the Unix epoch.
    pub author_time: i64,
    pub summary: String,
    /// Which side of a conflict it's on, for [`LogFilter::conflict`]: ours
    /// is HEAD's.
    pub side: Option<crate::Side>,
}

const FIELD: char = '\u{1f}';
const FORMAT: &str = "--format=%H%x1f%P%x1f%aN%x1f%aE%x1f%at%x1f%s";
/// [`FORMAT`] with `<` or `>` in front of each commit, for `--left-right`.
const FORMAT_SIDES: &str = "--format=%m%H%x1f%P%x1f%aN%x1f%aE%x1f%at%x1f%s";

fn parse(record: &str) -> Result<CommitInfo> {
    let mut fields = record.splitn(6, FIELD);
    let mut next = || {
        fields
            .next()
            .ok_or_else(|| Error::Parse(format!("git log: {record:?}")))
    };
    let first = next()?.trim_start_matches('\n');
    let (side, first) = match first.chars().next() {
        Some('<') => (Some(crate::Side::Ours), &first[1..]),
        Some('>') => (Some(crate::Side::Theirs), &first[1..]),
        _ => (None, first),
    };
    let oid = Oid::new(first);
    let parents = next()?.split_whitespace().map(Oid::new).collect();
    let author_name = next()?.to_owned();
    let author_email = next()?.to_owned();
    let author_time = next()?
        .parse()
        .map_err(|_| Error::Parse(format!("git log time: {record:?}")))?;
    let summary = next()?.to_owned();
    Ok(CommitInfo {
        oid,
        parents,
        graph_parents: None,
        author_name,
        author_email,
        author_time,
        summary,
        side,
    })
}

impl Repository {
    /// Up to `limit` commits in topological order, newest first, skipping the
    /// first `skip`. An unborn HEAD has no history.
    pub fn log(&self, scope: &LogScope, skip: usize, limit: usize) -> Result<Vec<CommitInfo>> {
        self.log_filtered(scope, &LogFilter::default(), skip, limit)
    }

    /// Like [`Self::log`], keeping only commits that match `filter`.
    pub fn log_filtered(
        &self,
        scope: &LogScope,
        filter: &LogFilter,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<CommitInfo>> {
        let mut incoming = None;
        let Some(args) = self.log_args(scope, filter, Some((skip, limit)), &mut incoming)? else {
            return Ok(Vec::new());
        };
        let output = self
            .git()
            .run(&self.git().command(args).cwd(self.root()))
            .map_err(|error| bad_pattern(error, filter))?;
        let mut commits = output
            .stdout_lossy()
            .split('\0')
            .filter(|record| !record.trim().is_empty())
            .map(parse)
            .collect::<Result<Vec<_>>>()?;
        mark_sides(&mut commits, incoming.as_ref());
        if outlines(filter) {
            self.restore_real_parents(&mut commits)?;
        }
        Ok(commits)
    }

    /// Keeps the parents `git log` rewrote for the graph, and puts the
    /// real ones back: actions such as Squash or Reword need those.
    fn restore_real_parents(&self, commits: &mut [CommitInfo]) -> Result<()> {
        if commits.is_empty() {
            return Ok(());
        }
        let mut input = String::new();
        for commit in commits.iter() {
            input.push_str(commit.oid.as_str());
            input.push('\n');
        }
        let output = self.git().run(
            &self
                .git()
                .command(["rev-list", "--no-walk=unsorted", "--parents", "--stdin"])
                .stdin(input.into_bytes())
                .cwd(self.root()),
        )?;
        let real: std::collections::HashMap<String, Vec<Oid>> = output
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let mut oids = line.split_whitespace();
                let oid = oids.next()?.to_owned();
                Some((oid, oids.map(Oid::new).collect()))
            })
            .collect();
        for commit in commits {
            if let Some(parents) = real.get(commit.oid.as_str()) {
                let drawn = std::mem::replace(&mut commit.parents, parents.clone());
                commit.graph_parents = Some(drawn);
            }
        }
        Ok(())
    }

    /// Reads the history a page at a time from one `git log`, so each page
    /// costs only its own commits. [`Self::log_filtered`] with `--skip`
    /// walks every skipped commit again.
    pub fn log_reader(&self, scope: &LogScope, filter: &LogFilter) -> Result<LogReader> {
        let mut incoming = None;
        let stream = match self.log_args(scope, filter, None, &mut incoming)? {
            Some(args) => Some(
                self.git()
                    .stream(&self.git().command(args).cwd(self.root()))?,
            ),
            None => None,
        };
        Ok(LogReader {
            stream,
            outline: outlines(filter).then(|| self.clone()),
            incoming,
        })
    }

    /// Whether the repository has the commit `sha`.
    #[must_use]
    pub fn has_commit(&self, sha: &str) -> bool {
        let spec = format!("{sha}^{{commit}}");
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command(["cat-file", "-e", spec.as_str()])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success())
    }

    /// Whether the commit `ancestor` is in the history of the commit
    /// `descendant` (or is it). False when either is missing.
    #[must_use]
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> bool {
        let commit = |sha: &str| format!("{sha}^{{commit}}");
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command([
                        "merge-base",
                        "--is-ancestor",
                        commit(ancestor).as_str(),
                        commit(descendant).as_str(),
                    ])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success())
    }

    /// Whether `path` names a file, in the work tree or at HEAD (a deleted
    /// file's history is still a file's).
    pub(crate) fn is_file(&self, path: &std::path::Path) -> bool {
        if self.root().join(path).is_file() {
            return true;
        }
        let spec = format!("HEAD:{}", path.to_string_lossy());
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command(["cat-file", "-t", spec.as_str()])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success() && output.stdout_lossy().trim() == "blob")
    }

    /// `git log` arguments, or `None` when there is no history to read.
    fn log_args(
        &self,
        scope: &LogScope,
        filter: &LogFilter,
        page: Option<(usize, usize)>,
        // Set to the commit being applied, for `filter.conflict`.
        incoming: &mut Option<Oid>,
    ) -> Result<Option<Vec<std::ffi::OsString>>> {
        let unborn = matches!(
            scope,
            LogScope::Head | LogScope::All | LogScope::AllExcept(_)
        ) && self.head_is_unborn()?;
        if *scope == LogScope::Head && unborn {
            return Ok(None);
        }
        let mut args = vec![
            "log".to_owned(),
            "-z".to_owned(),
            "--topo-order".to_owned(),
            "--no-color".to_owned(),
            FORMAT.to_owned(),
        ];
        if let Some((skip, limit)) = page {
            args.extend([format!("--skip={skip}"), format!("--max-count={limit}")]);
        }
        if filter.message.is_some() || filter.author.is_some() || filter.committer.is_some() {
            args.extend(
                ["--regexp-ignore-case", "--fixed-strings", "--all-match"].map(str::to_owned),
            );
        }
        if let Some(message) = &filter.message {
            args.push(format!("--grep={message}"));
        }
        if let Some(author) = &filter.author {
            // Match the names the mailmap gives, which the list shows.
            args.push("--use-mailmap".to_owned());
            args.push(format!("--author={author}"));
        }
        if let Some(committer) = &filter.committer {
            // Matched against the names as recorded: the mailmap only
            // reaches committers Git also maps as authors.
            args.push(format!("--committer={committer}"));
        }
        if filter.no_merges {
            args.push("--no-merges".to_owned());
        }
        if outlines(filter) {
            // Parents are rewritten to the nearest listed commit, so the
            // graph still joins up. Only branches, remote branches, tags
            // and HEAD count, not stashes or notes, and not hidden ones.
            args.push("--simplify-by-decoration".to_owned());
            if let LogScope::AllExcept(hidden) = scope {
                args.extend(
                    hidden
                        .iter()
                        .map(|r| format!("--decorate-refs-exclude={r}")),
                );
            }
            args.extend(
                ["refs/heads/", "refs/remotes/", "refs/tags/", "HEAD"]
                    .map(|r| format!("--decorate-refs={r}")),
            );
        }
        if let Some(code) = &filter.code {
            args.push(format!("-S{code}"));
        }
        if let Some(pattern) = &filter.changed {
            // A streamed log reports a broken pattern only once read, as
            // Git's own words, so compile it first: a diff of nothing
            // still compiles the pattern, whatever HEAD is.
            if let Err(error) = self.git().run(
                &self
                    .git()
                    .command([
                        "diff",
                        "--no-index",
                        "--quiet",
                        &format!("-G{pattern}"),
                        "/dev/null",
                        "/dev/null",
                    ])
                    .cwd(self.root()),
            ) {
                let error = bad_pattern(error, filter);
                if matches!(error, crate::Error::Refused(_)) {
                    return Err(error);
                }
            }
            args.push(format!("-G{pattern}"));
        }
        if let Some(object) = &filter.object {
            if !is_object_id(object) {
                return Err(crate::Error::Refused(format!(
                    "{object} isn't an object ID."
                )));
            }
            args.push(format!("--find-object={object}"));
        }
        if filter.first_parent {
            args.push("--first-parent".to_owned());
        }
        if let Some(since) = &filter.since {
            args.push(format!("--since={since}"));
        }
        if let Some(until) = &filter.until {
            args.push(format!("--until={until}"));
        }
        if let Some(path) = &filter.conflict {
            let (other, merging) = self.conflict_other_side()?;
            if merging {
                // Each side's commits since they split, as `log --merge`.
                if let Some(format) = args.iter_mut().find(|arg| *arg == FORMAT) {
                    FORMAT_SIDES.clone_into(format);
                }
                args.extend([
                    "--left-right".to_owned(),
                    format!("HEAD...{}", other.as_str()),
                ]);
            } else {
                // One commit being applied: its own change against what
                // HEAD changed since that commit's parents. Sides are
                // marked as they're read.
                args.extend([
                    "HEAD".to_owned(),
                    other.as_str().to_owned(),
                    "--not".to_owned(),
                    format!("{}^@", other.as_str()),
                ]);
                *incoming = Some(other);
            }
            args.push("--".to_owned());
            let mut args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
            args.push(path.as_os_str().to_owned());
            return Ok(Some(args));
        }
        let revisions = [
            filter.function.as_ref().and_then(|f| f.revision.as_deref()),
            filter.lines.as_ref().and_then(|l| l.revision.as_deref()),
        ];
        if let Some(revision) = revisions.into_iter().flatten().find(|r| r.starts_with('-')) {
            return Err(crate::Error::Refused(format!(
                "{revision} isn't a revision."
            )));
        }
        if let Some(function) = &filter.function {
            if unborn && function.revision.is_none() {
                return Ok(None);
            }
            let revision = function
                .revision
                .clone()
                .unwrap_or_else(|| "HEAD".to_owned());
            let range = match &function.at {
                FunctionAt::Line(line) => {
                    let (start, end) = self.function_around(&function.path, &revision, *line)?;
                    format!("-L{start},{end}:{}", function.path.to_string_lossy())
                }
                FunctionAt::Name(name) => {
                    let range = format!(
                        "-L:{}:{}",
                        literal_funcname(name),
                        function.path.to_string_lossy()
                    );
                    self.check_funcname(&range, &revision, name, &function.path)?;
                    range
                }
            };
            args.extend(["-s".to_owned(), range, revision, "--".to_owned()]);
            return Ok(Some(args.into_iter().map(Into::into).collect()));
        }
        // Git follows lines from one revision only, so a line range sets
        // where the history starts, and needs no paths.
        if let Some(lines) = &filter.lines {
            if unborn && lines.revision.is_none() {
                return Ok(None);
            }
            args.push("-s".to_owned());
            args.push(format!(
                "-L{},{}:{}",
                lines.start,
                lines.end.max(lines.start),
                lines.path.to_string_lossy()
            ));
            args.push(lines.revision.clone().unwrap_or_else(|| "HEAD".to_owned()));
            args.push("--".to_owned());
            return Ok(Some(args.into_iter().map(Into::into).collect()));
        }
        match scope {
            LogScope::All => {
                args.extend(["--branches", "--remotes", "--tags"].map(str::to_owned));
                if !unborn {
                    args.push("HEAD".to_owned());
                }
            }
            LogScope::AllExcept(hidden) => {
                // Each `--exclude` holds for the next `--branches`,
                // `--remotes` or `--tags`, named without that prefix.
                for (prefix, option) in [
                    ("refs/heads/", "--branches"),
                    ("refs/remotes/", "--remotes"),
                    ("refs/tags/", "--tags"),
                ] {
                    args.extend(
                        hidden
                            .iter()
                            .filter_map(|r| r.strip_prefix(prefix))
                            .map(|name| format!("--exclude={name}")),
                    );
                    args.push(option.to_owned());
                }
                if !unborn {
                    args.push("HEAD".to_owned());
                }
            }
            LogScope::Head => args.push("HEAD".to_owned()),
            LogScope::Refs(refs) => args.extend(refs.iter().cloned()),
        }
        // Only what names a commit here: a ref that is gone mustn't
        // fail the whole history.
        args.extend(
            filter
                .also
                .iter()
                .filter(|rev| !rev.starts_with('-') && self.commit_of(rev).is_some())
                .cloned(),
        );
        // A file's history goes on past its renames; Git can only follow
        // a single file, not a folder.
        if filter
            .path
            .as_deref()
            .is_some_and(|path| self.is_file(path))
        {
            args.push("--follow".to_owned());
        }
        args.push("--".to_owned());
        let mut args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        if let Some(path) = &filter.path {
            args.push(path.as_os_str().to_owned());
        }
        Ok(Some(args))
    }
}

/// A history being read a page at a time; see [`Repository::log_reader`].
/// Dropping it stops the `git log` behind it.
#[derive(Debug)]
pub struct LogReader {
    stream: Option<crate::OutputStream>,
    /// Set when the history skips commits, to read their real parents.
    outline: Option<Repository>,
    /// The commit being applied, for [`LogFilter::conflict`].
    incoming: Option<Oid>,
}

/// Marks the commit being applied as incoming and the rest as HEAD's.
fn mark_sides(commits: &mut [CommitInfo], incoming: Option<&Oid>) {
    let Some(incoming) = incoming else {
        return;
    };
    for commit in commits {
        commit.side = Some(if commit.oid == *incoming {
            crate::Side::Theirs
        } else {
            crate::Side::Ours
        });
    }
}

impl LogReader {
    /// Up to `limit` more commits; fewer only at the end of the history.
    pub fn next_page(&mut self, limit: usize) -> Result<Vec<CommitInfo>> {
        let mut page = Vec::with_capacity(limit.min(4096));
        let Some(stream) = self.stream.as_mut() else {
            return Ok(page);
        };
        while page.len() < limit {
            let Some(record) = stream.next_record(0)? else {
                self.stream = None;
                break;
            };
            let record = String::from_utf8_lossy(&record);
            if record.trim().is_empty() {
                continue;
            }
            page.push(parse(&record)?);
        }
        mark_sides(&mut page, self.incoming.as_ref());
        if let Some(repository) = &self.outline {
            repository.restore_real_parents(&mut page)?;
        }
        Ok(page)
    }

    /// Whether the history has been read to its end.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.stream.is_none()
    }
}

impl Repository {
    /// How Git cites a commit in prose: `abc1234 (Fix the thing,
    /// 2026-12-01)`, its `reference` format.
    pub fn commit_reference(&self, oid: &Oid) -> Result<String> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "show",
                    "-s",
                    "--no-color",
                    "--format=reference",
                    oid.as_str(),
                    "--",
                ])
                .cwd(self.root()),
        )?;
        Ok(output.stdout_lossy().trim_end().to_owned())
    }

    /// The full details of one commit.
    pub fn commit_details(&self, oid: &Oid) -> Result<CommitDetails> {
        let format =
            "--format=%H%x1f%P%x1f%aN%x1f%aE%x1f%at%x1f%cN%x1f%cE%x1f%ct%x1f%G?%x1f%N%x1f%B";
        let output = self.git().run(
            &self
                .git()
                .command(["show", "-s", "--no-color", format, oid.as_str(), "--"])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let fields: Vec<&str> = text.splitn(11, FIELD).collect();
        let [
            hash,
            parents,
            an,
            ae,
            at,
            cn,
            ce,
            ct,
            signature,
            notes,
            message,
        ] = fields[..]
        else {
            return Err(Error::Parse(format!(
                "unexpected commit record for {}",
                oid.as_str()
            )));
        };
        let time = |value: &str| {
            value
                .trim()
                .parse()
                .map_err(|_| Error::Parse(format!("bad commit time {value:?}")))
        };
        let mut signature = SignatureStatus::parse(signature);
        // Git says N for an SSH signature it has no allowed signers list
        // for: it is signed, just not checked.
        if signature == SignatureStatus::Unsigned && self.has_signature_header(oid).unwrap_or(false)
        {
            signature = SignatureStatus::Unknown;
        }
        Ok(CommitDetails {
            oid: Oid::new(hash.trim()),
            parents: parents.split_whitespace().map(Oid::new).collect(),
            author_name: an.to_owned(),
            author_email: ae.to_owned(),
            author_time: time(at)?,
            committer_name: cn.to_owned(),
            committer_email: ce.to_owned(),
            committer_time: time(ct)?,
            message: message.trim_end().to_owned(),
            signature,
            notes: Some(notes.trim().to_owned()).filter(|notes| !notes.is_empty()),
        })
    }

    /// Whether commit `oid` carries a signature header, checked or not.
    pub(crate) fn has_signature_header(&self, oid: &Oid) -> Result<bool> {
        let raw = self.git().run(
            &self
                .git()
                .command(["cat-file", "commit", "--end-of-options", oid.as_str()])
                .cwd(self.root()),
        )?;
        let raw = raw.stdout_lossy();
        let headers = raw.split("\n\n").next().unwrap_or_default();
        // The header for the repository's own hash: SHA-1 IDs are 40 digits.
        let header = if oid.as_str().len() == 40 {
            "gpgsig "
        } else {
            "gpgsig-sha256 "
        };
        Ok(headers.lines().any(|line| line.starts_with(header)))
    }

    /// Sets the note on a commit (`git notes`), replacing any it has. An
    /// empty note removes it.
    pub fn set_note(&self, oid: &Oid, note: &str) -> Result<()> {
        let git = self.git();
        let note = note.trim();
        let command = if note.is_empty() {
            git.command(["notes", "remove", "--ignore-missing", oid.as_str()])
        } else {
            git.command(["notes", "add", "-f", "-F", "-", oid.as_str()])
                .stdin(format!("{note}\n"))
        };
        git.run(&command.cwd(self.root()))?;
        Ok(())
    }
}

impl Repository {
    /// The commit the operation in progress brings in: what a merge merges
    /// (`true`), or the commit a rebase, cherry-pick or revert is applying.
    fn conflict_other_side(&self) -> Result<(Oid, bool)> {
        let git = self.git();
        for name in [
            "MERGE_HEAD",
            "REBASE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
        ] {
            let output = git.run_unchecked(
                &git.command(["rev-parse", "-q", "--verify", &format!("{name}^{{commit}}")])
                    .cwd(self.root()),
            )?;
            let oid = output.stdout_lossy().trim().to_owned();
            if output.status.success() && !oid.is_empty() {
                return Ok((Oid::new(&oid), name == "MERGE_HEAD"));
            }
        }
        Err(crate::Error::Refused(
            "Nothing is being merged, rebased, cherry-picked or reverted now.".to_owned(),
        ))
    }

    /// The lines of the function around `line` of `path` at `revision`,
    /// by Git's own rules for where the file's functions start and end
    /// (`git grep --function-context`).
    fn function_around(
        &self,
        path: &std::path::Path,
        revision: &str,
        line: u32,
    ) -> Result<(u32, u32)> {
        let git = self.git();
        let spec = format!("{revision}:{}", path.to_string_lossy());
        let refused = || {
            crate::Error::Refused(format!(
                "Line {line} of {} isn't in a function Git can find.",
                path.display()
            ))
        };
        self.check_file_at(revision, path)?;
        let blob = git.run(
            &git.command(["cat-file", "blob", spec.as_str()])
                .cwd(self.root()),
        )?;
        let text = String::from_utf8_lossy(&blob.stdout);
        let mut lines: Vec<&str> = text.split('\n').collect();
        // A final newline ends the last line rather than starting another.
        if text.ends_with('\n') {
            lines.pop();
        }
        if line == 0 {
            return Err(refused());
        }
        // A blank line is the same in every function: look back to the
        // nearest line with text, as it's most likely the function's end.
        let index = usize::try_from(line.saturating_sub(1)).unwrap_or(usize::MAX);
        let (index, raw) = lines
            .get(..=index.min(lines.len().saturating_sub(1)))
            .filter(|_| index < lines.len())
            .and_then(|before| {
                before
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, raw)| !raw.trim().is_empty())
            })
            .ok_or_else(refused)?;
        let line = u32::try_from(index + 1).map_err(|_| refused())?;
        let bare = raw.trim_end_matches('\r');
        // Lines exactly like this one; Git matches before a line's `\r`.
        let carriage = if bare.len() == raw.len() { "" } else { "." };
        let exact = format!("^{}{carriage}$", literal_bre(bare));
        let output = git.run_unchecked(
            &git.command([
                std::ffi::OsString::from("--literal-pathspecs"),
                "grep".into(),
                "-h".into(),
                "-n".into(),
                "-W".into(),
                "--basic-regexp".into(),
                "--no-color".into(),
                "--no-column".into(),
                "-e".into(),
                exact.clone().into(),
                revision.into(),
                "--".into(),
                path.as_os_str().to_owned(),
            ])
            .cwd(self.root()),
        )?;
        // `-L:<funcname>:` only finds functions' first lines.
        let is_header = git
            .run_unchecked(
                &git.command([
                    std::ffi::OsString::from("log"),
                    "-s".into(),
                    "--max-count=0".into(),
                    format!("-L:{}:{}", exact.replace(':', "."), path.to_string_lossy()).into(),
                    revision.into(),
                    "--".into(),
                ])
                .cwd(self.root()),
            )?
            .status
            .success();
        block_around(&output.stdout_lossy(), line, is_header).ok_or_else(refused)
    }

    /// Refuses, in words, a revision Git can't find or that lacks `path`.
    fn check_file_at(&self, revision: &str, path: &std::path::Path) -> Result<()> {
        let git = self.git();
        let found = |spec: String| {
            git.run_unchecked(
                &git.command(["cat-file", "-e", spec.as_str()])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success())
        };
        if !found(format!("{revision}^{{commit}}")) {
            return Err(crate::Error::Refused(format!(
                "Git can't find the commit {revision}."
            )));
        }
        let kind = git
            .run_unchecked(
                &git.command([
                    "cat-file".to_owned(),
                    "-t".to_owned(),
                    format!("{revision}:{}", path.to_string_lossy()),
                ])
                .cwd(self.root()),
            )
            .map_or_default(|output| output.stdout_lossy().trim().to_owned());
        if kind != "blob" {
            return Err(crate::Error::Refused(format!(
                "{} isn't in {revision}.",
                path.display()
            )));
        }
        Ok(())
    }

    /// Refuses, in words, a function name Git finds no function for.
    fn check_funcname(
        &self,
        range: &str,
        revision: &str,
        name: &str,
        path: &std::path::Path,
    ) -> Result<()> {
        self.check_file_at(revision, path)?;
        let git = self.git();
        let output = git.run_unchecked(
            &git.command(["log", "-s", "--max-count=0", range, revision, "--"])
                .cwd(self.root()),
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(crate::Error::Refused(format!(
                "Git finds no function named {name} in {}.",
                path.display()
            )))
        }
    }
}

/// Git's "invalid regex" for a `changed:` pattern, in words for people.
fn bad_pattern(error: crate::Error, filter: &LogFilter) -> crate::Error {
    let crate::Error::Failed { record } = &error else {
        return error;
    };
    match record.stderr.split_once("invalid regex: ") {
        Some((_, why)) if filter.changed.is_some() => crate::Error::Refused(format!(
            "That pattern isn't a valid regular expression ({}). Put a \\ before characters such as ( or [ to match them as text.",
            why.trim()
        )),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_function_block_around_a_line() {
        // `/// b` and `fn b` follow `fn a`'s end without a break.
        let output = "1-/// a\n2=fn a() {\n3:  x\n4-}\n5-/// b\n6=fn b() {\n7:  x\n--\n9=fn c() {\n10-  y\n11:}\n";
        assert_eq!(block_around(output, 3, false), Some((2, 5)));
        assert_eq!(block_around(output, 7, false), Some((6, 7)));
        assert_eq!(block_around(output, 11, false), Some((9, 11)));
        assert_eq!(block_around(output, 8, false), None);
        // A matching first line, right after another function's end, and
        // twins of it.
        let twins = "1=fn a() {\n2-}\n3:fn dup() {\n4-  x\n5-}\n6:fn dup() {\n7-}\n";
        assert_eq!(block_around(twins, 3, true), Some((3, 5)));
        assert_eq!(block_around(twins, 6, true), Some((6, 7)));
        assert_eq!(literal_funcname("Foo::new*"), "Foo..new\\*");
    }

    #[test]
    fn parses_records_with_odd_summaries() {
        let info = parse(
            "abc\u{1f}p1 p2\u{1f}Ada\u{1f}ada@example.com\u{1f}1700000000\u{1f}Fix: a | b \u{1f} c",
        )
        .unwrap();
        assert_eq!(info.oid, Oid::new("abc"));
        assert_eq!(info.parents, [Oid::new("p1"), Oid::new("p2")]);
        assert_eq!(info.author_time, 1_700_000_000);
        assert_eq!(info.summary, "Fix: a | b \u{1f} c");
        assert!(parse("abc\u{1f}only").is_err());
    }
}
