//! Partial patches: the selected lines of one file's diff, ready for
//! `git apply`, so lines can be staged, unstaged or discarded on their own.

use std::{collections::HashMap, fmt::Write as _};

use crate::{Repository, Result};

/// Which side of the diff a line number counts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineSide {
    /// The old file: removed and context lines.
    Old,
    /// The new file: added and context lines.
    New,
}

/// A line of the diff, by its number on one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinePosition {
    pub side: LineSide,
    pub line: usize,
}

impl LinePosition {
    #[must_use]
    pub fn new(side: LineSide, line: usize) -> Self {
        Self { side, line }
    }
}

/// What applying a partial patch does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyMode {
    /// Adds the selected work tree changes to the index (from an unstaged
    /// diff).
    Stage,
    /// Takes the selected changes back out of the index (from a staged diff).
    Unstage,
    /// Reverts the selected changes in the work tree (from an unstaged diff).
    /// The index is left alone.
    Discard,
    /// Brings the selected changes into the work tree (from a commit's
    /// diff), as a cherry-pick of just those lines would. The index is left
    /// alone.
    Apply,
}

impl ApplyMode {
    /// Whether the patch is applied in reverse.
    fn reverse(self) -> bool {
        !matches!(self, Self::Stage | Self::Apply)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Context,
    Removed,
    Added,
    /// `\ No newline at end of file`, which belongs to the line before it.
    NoNewline,
}

pub(crate) struct Line<'a> {
    pub(crate) kind: Kind,
    pub(crate) text: &'a str,
    pub(crate) old: usize,
    pub(crate) new: usize,
}

pub(crate) struct Hunk<'a> {
    old_start: usize,
    new_start: usize,
    /// What follows the second `@@`, such as a function name.
    tail: &'a str,
    pub(crate) lines: Vec<Line<'a>>,
}

/// Lines of `text`, each keeping its `\n` (and any `\r` before it).
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n')
}

/// Undoes Git's C-style quoting of a path in a patch header.
pub(crate) fn unquote(path: &str) -> String {
    let Some(inner) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_owned();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes().peekable();
    while let Some(b) = chars.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match chars.next() {
            Some(b'a') => bytes.push(0x07),
            Some(b'b') => bytes.push(0x08),
            Some(b'f') => bytes.push(0x0c),
            Some(b'n') => bytes.push(b'\n'),
            Some(b'r') => bytes.push(b'\r'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'v') => bytes.push(0x0b),
            Some(d @ b'0'..=b'7') => {
                let mut value = u32::from(d - b'0');
                for _ in 0..2 {
                    if let Some(&next @ b'0'..=b'7') = chars.peek() {
                        value = value * 8 + u32::from(next - b'0');
                        chars.next();
                    }
                }
                bytes.push(u8::try_from(value).unwrap_or(b'?'));
            }
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The path a `---` or `+++` header names, without its `a/` or `b/`, or
/// `None` for `/dev/null`. [`Repository::diff`] always asks for those
/// prefixes, so settings like `diff.noprefix` can't change them.
pub(crate) fn header_path(line: &str, marker: &str, prefix: &str) -> Option<String> {
    let rest = line.strip_prefix(marker)?.trim_end_matches(['\n', '\r']);
    let rest = rest.split('\t').next().unwrap_or(rest);
    let path = unquote(rest);
    path.strip_prefix(prefix).map(str::to_owned)
}

/// Splits `patch` into its files' sections, each from its `diff` line to
/// the next. One pass over the patch.
///
/// A merge conflict's combined diff (`diff --cc`) starts a section of its
/// own, and a `* Unmerged path` line, which `git diff --cached` prints for
/// a conflicted file, ends one, so neither becomes part of the file before
/// it.
pub(crate) fn split_sections(patch: &str) -> Vec<&str> {
    let mut sections = Vec::new();
    let mut start = None;
    let mut offset = 0;
    for line in lines(patch) {
        let starts = ["diff --git ", "diff --cc ", "diff --combined "]
            .iter()
            .any(|header| line.starts_with(header));
        if starts || line.starts_with("* Unmerged path ") {
            if let Some(start) = start.take() {
                sections.push(&patch[start..offset]);
            }
            if starts {
                start = Some(offset);
            }
        }
        offset += line.len();
    }
    if let Some(start) = start {
        sections.push(&patch[start..]);
    }
    sections
}

/// A file section's header text, the path it is listed under, and its
/// hunks' text, which is `None` when it has no hunks (such as a binary file
/// or a mode change) or is a combined diff of a merge conflict.
///
/// The path is the new one, or the old one for a deleted file, as the diff
/// view lists the file. A rename's old path doesn't count: it can be another
/// section's new path, as when two files swap names.
pub(crate) fn parse_section(section: &str) -> (&str, Option<String>, Option<&str>) {
    if !section.starts_with("diff --git ") {
        return (section, None, None);
    }
    let (mut old, mut new) = (None, None);
    let mut at = 0;
    for line in lines(section) {
        if line.starts_with("@@") {
            return (&section[..at], new.or(old), Some(&section[at..]));
        }
        old = old.or_else(|| header_path(line, "--- ", "a/"));
        new = new.or_else(|| header_path(line, "+++ ", "b/"));
        at += line.len();
    }
    (section, new.or(old), None)
}

/// The sections of `patch` listed under `file`, each as its header text and
/// hunks' text. A file whose type changed (say to a symlink) has two: its
/// deletion, then its addition.
fn file_sections<'a>(patch: &'a str, file: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    split_sections(patch)
        .into_iter()
        .filter_map(move |section| {
            let (header, listed, body) = parse_section(section);
            (listed.as_deref() == Some(file)).then_some((header, body?))
        })
}

fn parse_range(text: &str) -> Option<usize> {
    let start = text.split(',').next()?;
    start.parse().ok()
}

pub(crate) fn parse_hunks(body: &str) -> Option<Vec<Hunk<'_>>> {
    let mut hunks: Vec<Hunk<'_>> = Vec::new();
    let (mut old, mut new) = (0, 0);
    for line in lines(body) {
        if let Some(rest) = line.strip_prefix("@@ -") {
            let (ranges, tail) = rest.split_once(" @@")?;
            let (old_range, new_range) = ranges.split_once(" +")?;
            old = parse_range(old_range)?;
            new = parse_range(new_range)?;
            hunks.push(Hunk {
                old_start: old,
                new_start: new,
                tail,
                lines: Vec::new(),
            });
            continue;
        }
        let hunk = hunks.last_mut()?;
        let (kind, text) = match line.as_bytes().first() {
            Some(b' ') => (Kind::Context, &line[1..]),
            Some(b'-') => (Kind::Removed, &line[1..]),
            Some(b'+') => (Kind::Added, &line[1..]),
            Some(b'\\') => (Kind::NoNewline, line),
            // An empty context line from a tool that trims trailing spaces.
            Some(b'\n' | b'\r') => (Kind::Context, line),
            _ => return None,
        };
        hunk.lines.push(Line {
            kind,
            text,
            old,
            new,
        });
        match kind {
            Kind::Context => {
                old += 1;
                new += 1;
            }
            Kind::Removed => old += 1,
            Kind::Added => new += 1,
            Kind::NoNewline => {}
        }
    }
    Some(hunks)
}

fn matches(line: &Line<'_>, position: LinePosition) -> bool {
    match position.side {
        LineSide::Old => {
            matches!(line.kind, Kind::Context | Kind::Removed) && line.old == position.line
        }
        LineSide::New => {
            matches!(line.kind, Kind::Context | Kind::Added) && line.new == position.line
        }
    }
}

/// The first and last changed line of each hunk of `file` in `patch`, in
/// diff order, for acting on a whole hunk with [`partial_patch`]. Empty when
/// the file isn't in the patch or has no hunks. A file whose type changed
/// has the hunks of both its sections.
///
/// This walks the whole patch, so for every file of a large patch use
/// [`PatchHunks`] instead.
#[must_use]
pub fn hunk_changes(patch: &str, file: &str) -> Vec<(LinePosition, LinePosition)> {
    file_sections(patch, file)
        .flat_map(|(_, body)| body_changes(body))
        .collect()
}

/// The first and last changed line of each hunk in a file section's body.
fn body_changes(body: &str) -> Vec<(LinePosition, LinePosition)> {
    let position = |line: &Line<'_>| match line.kind {
        Kind::Removed => Some(LinePosition::new(LineSide::Old, line.old)),
        Kind::Added => Some(LinePosition::new(LineSide::New, line.new)),
        Kind::Context | Kind::NoNewline => None,
    };
    parse_hunks(body)
        .unwrap_or_default()
        .iter()
        .filter_map(|hunk| {
            let first = hunk.lines.iter().find_map(position)?;
            let last = hunk.lines.iter().rev().find_map(position)?;
            Some((first, last))
        })
        .collect()
}

/// [`hunk_changes`] for every file of a patch, worked out in one pass.
///
/// Asking [`hunk_changes`] for each file walks the whole patch each time,
/// which for a diff of thousands of files is billions of lines.
#[derive(Clone, Debug, Default)]
pub struct PatchHunks {
    /// The hunks of each path that has any, as [`hunk_changes`] finds them.
    by_path: HashMap<String, Vec<(LinePosition, LinePosition)>>,
}

impl PatchHunks {
    #[must_use]
    pub fn new(patch: &str) -> Self {
        let mut hunks = Self::default();
        for section in split_sections(patch) {
            let (_, Some(listed), Some(body)) = parse_section(section) else {
                continue;
            };
            hunks
                .by_path
                .entry(listed)
                .or_default()
                .extend(body_changes(body));
        }
        hunks
    }

    /// The same as [`hunk_changes`] on the patch for `file`.
    #[must_use]
    pub fn file(&self, file: &str) -> &[(LinePosition, LinePosition)] {
        self.by_path.get(file).map_or(&[], Vec::as_slice)
    }
}

/// Builds a patch of only the changed lines between `from` and `to` (in the
/// order the diff lists them, either way round) in `file`'s section of
/// `patch`. Unselected removals become context and unselected additions
/// drop out (the other way round for [`ApplyMode::Stage`]'s reverse modes),
/// so the result applies with [`Repository::apply_patch`] in `mode`.
///
/// Returns `None` when the file isn't in the patch, has no hunks (such as a
/// binary file), or the selection holds no changed line. Of a file whose
/// type changed, the section holding both ends of the selection is used.
#[must_use]
pub fn partial_patch(
    patch: &str,
    file: &str,
    from: LinePosition,
    to: LinePosition,
    mode: ApplyMode,
) -> Option<String> {
    file_sections(patch, file).find_map(|(header, body)| {
        let hunks = parse_hunks(body)?;
        let index_of = |position: LinePosition| {
            hunks
                .iter()
                .flat_map(|hunk| hunk.lines.iter())
                .position(|line| matches(line, position))
        };
        let (a, b) = (index_of(from)?, index_of(to)?);
        section_patch(header, &hunks, a.min(b)..=a.max(b), mode)
    })
}

/// Whether a section copies a file (`copy from` / `copy to`).
fn is_copy(header: &str) -> bool {
    header.lines().any(|line| line.starts_with("copy from "))
}

/// For a copy section, a plain header that changes the copy in place.
/// `git apply --reverse` keeps the copy flag and would recreate the source,
/// so undoing lines needs this; only the new side has to match. The `index`
/// line stays so checks on the file's kind still see it.
fn copy_header(header: &str) -> Option<String> {
    let new_path = header.lines().find_map(|line| line.strip_prefix("+++ "))?;
    let old_path = if let Some(rest) = new_path.strip_prefix("\"b/") {
        format!("\"a/{rest}")
    } else {
        format!("a/{}", new_path.strip_prefix("b/")?)
    };
    let index = header
        .lines()
        .find(|line| line.starts_with("index "))
        .map_or_else(String::new, |line| format!("{line}\n"));
    Some(format!(
        "diff --git {old_path} {new_path}\n{index}--- {old_path}\n+++ {new_path}\n"
    ))
}

/// [`partial_patch`] of one section, keeping the changed lines whose index
/// across its hunks is in `selected`.
fn section_patch(
    header: &str,
    hunks: &[Hunk<'_>],
    selected: std::ops::RangeInclusive<usize>,
    mode: ApplyMode,
) -> Option<String> {
    let reverse = mode.reverse();

    // Going forward, a copy section creates the copy from its source plus
    // the chosen lines, which is what applying them means.
    let mut out = if reverse && is_copy(header) {
        copy_header(header)?
    } else {
        header.to_owned()
    };
    let mut any = false;
    let mut index = 0;
    // How far the new side has moved from the old, from earlier hunks.
    let mut shift: isize = 0;
    for hunk in hunks {
        let mut body = String::new();
        let (mut old_count, mut new_count) = (0_usize, 0_usize);
        let mut changed = false;
        // Whether the line a `\ No newline` marker would follow was kept.
        let mut last_kept = false;
        for line in &hunk.lines {
            let chosen = selected.contains(&index);
            index += 1;
            let keep_as = match (line.kind, chosen) {
                (Kind::NoNewline, _) => {
                    if last_kept {
                        body.push_str(line.text);
                    }
                    continue;
                }
                (Kind::Context, _) => Some(' '),
                (Kind::Removed, true) => Some('-'),
                (Kind::Added, true) => Some('+'),
                // Going forward, an unselected removal stays in the file and
                // an unselected addition never arrives; in reverse, the
                // target already has the additions and lacks the removals.
                (Kind::Removed, false) => (!reverse).then_some(' '),
                (Kind::Added, false) => reverse.then_some(' '),
            };
            last_kept = keep_as.is_some();
            let Some(prefix) = keep_as else { continue };
            match prefix {
                ' ' => {
                    old_count += 1;
                    new_count += 1;
                }
                '-' => {
                    old_count += 1;
                    changed = true;
                }
                _ => {
                    new_count += 1;
                    changed = true;
                }
            }
            body.push(prefix);
            body.push_str(line.text);
        }
        if !changed {
            continue;
        }
        any = true;
        // `git apply` finds the side it applies to at its original place:
        // the old side going forward, the new side in reverse. The other
        // side's start follows from the hunks kept before this one.
        let (old_start, new_start) = if reverse {
            let new_start = hunk.new_start;
            (
                other_start(new_start, new_count, old_count, -shift),
                new_start,
            )
        } else {
            let old_start = hunk.old_start;
            (
                old_start,
                other_start(old_start, old_count, new_count, shift),
            )
        };
        shift += isize::try_from(new_count).unwrap_or(0) - isize::try_from(old_count).unwrap_or(0);
        let _ = write!(
            out,
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@{}",
            hunk.tail
        );
        out.push_str(&body);
    }
    any.then_some(out)
}

/// The start on one side of a hunk from the start on the other. A side with
/// no lines names the line before the hunk; otherwise its first line.
fn other_start(start: usize, count: usize, other_count: usize, shift: isize) -> usize {
    let before = if count == 0 {
        start
    } else {
        start.saturating_sub(1)
    };
    let before = before.saturating_add_signed(shift);
    if other_count == 0 { before } else { before + 1 }
}

impl Repository {
    /// Applies a patch from [`partial_patch`] built for the same `mode`.
    pub fn apply_patch(&self, patch: &str, mode: ApplyMode) -> Result<()> {
        let mut args = vec!["apply", "--whitespace=nowarn", "--recount"];
        match mode {
            ApplyMode::Stage => args.push("--cached"),
            ApplyMode::Unstage => args.extend(["--cached", "--reverse"]),
            ApplyMode::Discard => args.push("--reverse"),
            ApplyMode::Apply => {}
        }
        args.push("-");
        let git = self.git();
        git.run(
            &git.command(args)
                .cwd(self.work_tree()?)
                .stdin(patch.as_bytes().to_vec()),
        )
        .map(drop)
    }

    /// `commit` as an email-style patch (`git format-patch`), which
    /// [`Self::apply_patch_file`] or `git am` applies with its message and
    /// author.
    pub fn format_patch(&self, commit: &str) -> Result<String> {
        let output = self.git().run(
            &self
                .git()
                .command(["format-patch", "--stdout", "-1", commit, "--"])
                .cwd(self.root()),
        )?;
        Ok(output.stdout_lossy())
    }

    /// Writes [`Self::format_patch`] for `commit` to `path`.
    pub fn save_patch(&self, commit: &str, path: &std::path::Path) -> Result<()> {
        let text = self.format_patch(commit)?;
        std::fs::write(path, text).map_err(|source| crate::Error::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    /// `commits`, newest first as History lists them, as one email-style
    /// patch series (oldest first, numbered `[PATCH n/m]`), the way
    /// `git am` applies it in one go.
    pub fn format_patches(&self, commits: &[&str]) -> Result<String> {
        self.refuse_merges_in_series(commits)?;
        let output = self
            .git()
            .run(&self.patch_series_command(commits, None).cwd(self.root()))?;
        Ok(output.stdout_lossy())
    }

    /// Writes `commits`, newest first as History lists them, into the new
    /// or empty folder `folder` as numbered patch files (`0001-….patch`,
    /// oldest first), and returns their paths.
    pub fn save_patch_series(
        &self,
        commits: &[&str],
        folder: &std::path::Path,
    ) -> Result<Vec<std::path::PathBuf>> {
        self.refuse_merges_in_series(commits)?;
        let folder = &self.root().join(folder);
        self.ensure_empty_folder(folder)?;
        let output = self.git().run(
            &self
                .patch_series_command(commits, Some(folder))
                .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| self.root().join(line))
            .collect())
    }

    /// Refuses a folder with files in it, so a series never mixes with
    /// another.
    pub(crate) fn ensure_empty_folder(&self, folder: &std::path::Path) -> Result<()> {
        match std::fs::read_dir(folder) {
            Ok(mut entries) => {
                if entries.any(|entry| entry.is_ok_and(|entry| entry.file_name() != ".DS_Store")) {
                    return Err(crate::Error::Refused(format!(
                        "{} already has files in it. Choose a new or empty folder for the patches.",
                        folder.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(crate::Error::Io {
                    path: folder.to_path_buf(),
                    source,
                });
            }
        }
        Ok(())
    }

    fn patch_series_command(
        &self,
        commits: &[&str],
        folder: Option<&std::path::Path>,
    ) -> crate::runner::GitCommand {
        // A cover letter or base from the user's config would make the
        // series fail to apply, and a missing signature file fails outright.
        let mut args: Vec<std::ffi::OsString> = vec![
            "format-patch".into(),
            "--no-cover-letter".into(),
            "--no-base".into(),
            "--no-signature".into(),
        ];
        if commits.len() > 1 {
            args.push("--numbered".into());
        }
        match folder {
            Some(folder) => {
                args.push("-o".into());
                args.push(folder.as_os_str().to_owned());
            }
            None => args.push("--stdout".into()),
        }
        if let [commit] = commits {
            // A lone revision would mean "everything since".
            args.push("-1".into());
            args.push((*commit).into());
        } else {
            // Unsorted keeps the order given, and format-patch writes the
            // commits in reverse of it, so newest first comes out oldest first.
            args.push("--no-walk=unsorted".into());
            args.extend(commits.iter().map(std::ffi::OsString::from));
        }
        args.push("--".into());
        self.git().command(args)
    }

    /// `git format-patch` leaves merges out without a word, so a series
    /// with one would quietly be missing changes.
    pub(crate) fn refuse_merges_in_series(&self, commits: &[&str]) -> Result<()> {
        if commits.is_empty() {
            return Err(crate::Error::Refused(
                "Choose commits to save as patches.".to_owned(),
            ));
        }
        if commits.iter().any(|commit| commit.starts_with('-')) {
            return Err(crate::Error::Refused("That isn't a commit.".to_owned()));
        }
        let mut args = vec!["rev-list", "--no-walk=unsorted", "--min-parents=2"];
        args.extend(commits.iter().copied());
        args.push("--");
        let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
        if output.stdout_lossy().trim().is_empty() {
            Ok(())
        } else {
            Err(crate::Error::Refused(
                "A patch can't hold a merge, so leave merges out of the selection.".to_owned(),
            ))
        }
    }

    /// Applies several patch files in the order given. Email-style patches
    /// become commits in one `git am` session that stops on a conflict like
    /// a rebase; plain diffs all apply to the work tree and index together.
    /// Mixing the two is refused.
    pub fn apply_patch_files(&self, paths: &[std::path::PathBuf]) -> Result<crate::Integration> {
        let mut texts = Vec::with_capacity(paths.len());
        for path in paths {
            texts.push(std::fs::read(path).map_err(|source| crate::Error::Io {
                path: path.clone(),
                source,
            })?);
        }
        let mailbox = texts.iter().filter(|text| is_mail(text)).count();
        if paths.is_empty() {
            return Ok(crate::Integration::Completed);
        }
        if mailbox == paths.len() {
            return self.apply_mail(paths);
        }
        if mailbox > 0 {
            return Err(crate::Error::Refused(
                "Some of these are email-style patches that become commits and some are plain \
                 diffs. Apply each kind on its own."
                    .to_owned(),
            ));
        }
        // One patch on stdin, so a file that doesn't fit leaves nothing
        // half-applied; separate files would be applied one by one.
        let mut patch = Vec::new();
        for text in texts {
            patch.extend_from_slice(&text);
            if !patch.ends_with(b"\n") {
                patch.push(b'\n');
            }
        }
        let git = self.git();
        git.run(
            &git.command(["apply", "--3way", "--whitespace=nowarn", "-"])
                .cwd(self.work_tree()?)
                .stdin(patch),
        )?;
        Ok(crate::Integration::Completed)
    }

    /// `git am` for `paths`. A failure that isn't a conflict, like a patch
    /// that no longer fits or an empty one, puts everything back instead of
    /// leaving the series half-applied.
    fn apply_mail(&self, paths: &[std::path::PathBuf]) -> Result<crate::Integration> {
        let head = self
            .git()
            .run(
                &self
                    .git()
                    .command(["rev-parse", "-q", "--verify", "HEAD"])
                    .cwd(self.root()),
            )
            .ok();
        let mut args: Vec<std::ffi::OsString> = vec!["am".into(), "--3way".into(), "--".into()];
        args.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        match self.integrate(args) {
            Err(error @ crate::Error::Failed { .. })
                if self.in_progress() == Some(crate::InProgress::ApplyMailbox) =>
            {
                let before = head.map(|output| output.stdout_lossy().trim().to_owned());
                let applied = before
                    .as_deref()
                    .and_then(|before| {
                        self.git()
                            .run(
                                &self
                                    .git()
                                    .command(["rev-list", "--count", &format!("{before}..HEAD")])
                                    .cwd(self.root()),
                            )
                            .ok()
                    })
                    .map(|output| output.stdout_lossy().trim().to_owned());
                let _ = self
                    .git()
                    .run(&self.git().command(["am", "--abort"]).cwd(self.root()));
                let crate::Error::Failed { record } = &error else {
                    unreachable!()
                };
                let reason = record
                    .stdout
                    .lines()
                    .chain(record.stderr.lines())
                    .filter(|line| {
                        !line.trim().is_empty()
                            && !line.starts_with("hint:")
                            && !line.contains("git am --")
                            && !line.starts_with("When you have resolved")
                            && !line.starts_with("If you prefer")
                            && !line.starts_with("To restore")
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let applied = match applied.as_deref() {
                    Some("0") | None => String::new(),
                    Some(n) => format!(" The {n} that applied before it were taken back too."),
                };
                Err(crate::Error::Refused(format!(
                    "The patches couldn't be applied, so nothing changed.{applied}\n\n{reason}"
                )))
            }
            result => result,
        }
    }

    /// Applies a patch file. One made by `git format-patch` becomes commits
    /// with their messages and authors (`git am`), stopping on conflicts
    /// like a rebase; a plain diff changes the work tree and index, with
    /// conflict markers where it doesn't fit.
    pub fn apply_patch_file(&self, path: &std::path::Path) -> Result<crate::Integration> {
        let head = std::fs::read(path).map_err(|source| crate::Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let path = path.as_os_str().to_owned();
        if is_mail(&head) {
            return self.integrate(vec!["am".into(), "--3way".into(), "--".into(), path]);
        }
        let git = self.git();
        git.run(
            &git.command([
                std::ffi::OsString::from("apply"),
                "--3way".into(),
                "--whitespace=nowarn".into(),
                "--".into(),
                path,
            ])
            .cwd(self.work_tree()?),
        )?;
        Ok(crate::Integration::Completed)
    }
}

/// Whether `text` is an email-style patch for `git am`: an mbox
/// (`From <hash> …`) or a bare mail starting with its headers.
fn is_mail(text: &[u8]) -> bool {
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    text.starts_with(b"From ") || text.starts_with(b"From: ") || text.starts_with(b"Subject: ")
}

#[cfg(test)]
mod tests {
    use super::unquote;

    #[test]
    fn unquotes_c_style_escapes() {
        assert_eq!(unquote("plain name.txt"), "plain name.txt");
        assert_eq!(
            unquote(r#""a/\a\b\f\n\r\t\v\"\\.txt""#),
            "a/\u{7}\u{8}\u{c}\n\r\t\u{b}\"\\.txt"
        );
        // Octal bytes, which `core.quotePath` uses for UTF-8.
        assert_eq!(unquote(r#""b/caf\303\251.txt""#), "b/caf\u{e9}.txt");
    }
}
