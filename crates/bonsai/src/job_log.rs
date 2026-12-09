//! A CI job's log, read once into a compact form for the CI Runs view.
//!
//! The log is cleaned up as it's read (colour codes, GitHub's timestamps and
//! the services' markers go) and its lines are kept end to end in one
//! string, with a small fixed-size record per line. Scrolling, folding a
//! group and searching then work on that, never splitting the text again.
//! Logs can run to tens of megabytes, so only the last [`MAX_LINES`] lines
//! are kept, and the view says how many were left out.

use std::ops::Range;

/// The most lines kept: the last ones, where a job's failure usually is.
pub const MAX_LINES: usize = 200_000;
/// The most bytes of log read, from the end.
pub const MAX_BYTES: usize = 128 * 1024 * 1024;
/// The most matches a search lists.
pub const MAX_MATCHES: usize = 100_000;
/// The most bytes of one line drawn; the rest is still searched, copied and
/// saved.
pub const SHOWN_BYTES: usize = 2_000;

/// No group: a line outside every group.
const NONE: u32 = u32::MAX;

/// What a line is, for its colour and for jumping between errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Plain,
    Error,
    Warning,
    /// The first line of a group, which folds the lines after it.
    Group,
}

#[derive(Clone, Copy, Debug)]
struct Line {
    start: u32,
    len: u32,
    /// For a group's first line, that group; for any other line, the
    /// innermost group it's in, or [`NONE`].
    group: u32,
    kind: LineKind,
    /// How many groups it's in, for indenting.
    depth: u8,
}

/// A foldable run of lines: GitHub's and Azure's `##[group]`, the
/// `::group::` of Gitea and Forgejo runners, or a GitLab section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    /// The line that starts it.
    pub header: u32,
    /// The first line after it.
    pub end: u32,
    parent: u32,
    /// Folded when the log opens.
    pub folded: bool,
}

/// One search match: a byte range in one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub line: u32,
    pub start: u32,
    pub end: u32,
}

/// A whole CI job log, cleaned up to read.
#[derive(Debug, Default)]
pub struct JobLog {
    text: String,
    lines: Vec<Line>,
    groups: Vec<Group>,
    /// The first line of each run of error lines.
    errors: Vec<u32>,
    /// Lines left out from the start to stay within [`MAX_LINES`] and
    /// [`MAX_BYTES`].
    dropped: usize,
}

impl JobLog {
    /// Reads a log as a CI service sends it.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        // GitHub's logs start with a byte order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        // Keep the end: skip whole lines from the start past the limits.
        let mut from = 0;
        let mut dropped = 0;
        let cut = text.len().saturating_sub(MAX_BYTES);
        if cut > 0 {
            // From the line after the cut.
            from = text.as_bytes()[cut..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(text.len(), |at| cut + at + 1);
            dropped = count_lines(&text.as_bytes()[..from]);
        }
        let rest = &text[from..];
        let total = count_lines(rest.as_bytes());
        if total > MAX_LINES {
            let skip = total - MAX_LINES;
            let mut seen = 0;
            for (at, &b) in rest.as_bytes().iter().enumerate() {
                if b == b'\n' {
                    seen += 1;
                    if seen == skip {
                        from += at + 1;
                        break;
                    }
                }
            }
            dropped += skip;
        }
        let rest = &text[from..];
        let mut log = Self {
            text: String::with_capacity(rest.len() / 2),
            lines: Vec::with_capacity(count_lines(rest.as_bytes())),
            groups: Vec::new(),
            errors: Vec::new(),
            dropped,
        };
        let mut builder = Builder::default();
        for raw in rest.lines() {
            builder.push(&mut log, raw);
        }
        builder.finish(&mut log);
        log
    }

    /// How many lines are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// How many lines at the start were left out.
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// A line's text.
    #[must_use]
    pub fn line(&self, index: usize) -> &str {
        let line = self.lines[index];
        &self.text[line.start as usize..(line.start + line.len) as usize]
    }

    #[must_use]
    pub fn kind(&self, index: usize) -> LineKind {
        self.lines[index].kind
    }

    /// How many groups a line is in.
    #[must_use]
    pub fn depth(&self, index: usize) -> usize {
        usize::from(self.lines[index].depth)
    }

    /// The group a line starts, if it starts one.
    #[must_use]
    pub fn group_at(&self, index: usize) -> Option<usize> {
        let line = self.lines[index];
        (line.kind == LineKind::Group).then_some(line.group as usize)
    }

    #[must_use]
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// The first line of each run of error lines, in order.
    #[must_use]
    pub fn errors(&self) -> &[u32] {
        &self.errors
    }

    /// Whether a line reads as an error.
    #[must_use]
    pub fn is_error(&self, index: usize) -> bool {
        self.lines[index].kind == LineKind::Error
    }

    /// Each group's folding when the log opens: folded, unless it holds an
    /// error.
    #[must_use]
    pub fn initial_open(&self) -> Vec<bool> {
        self.groups.iter().map(|group| !group.folded).collect()
    }

    /// The groups a line is inside, innermost first.
    pub fn enclosing(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        let line = self.lines[index];
        let mut group = if line.kind == LineKind::Group {
            self.groups[line.group as usize].parent
        } else {
            line.group
        };
        std::iter::from_fn(move || {
            (group != NONE).then(|| {
                let at = group as usize;
                group = self.groups[at].parent;
                at
            })
        })
    }

    /// The lines shown with the groups open as `open` says, and the row of
    /// the longest of them (for the list's width).
    #[must_use]
    pub fn visible_rows(&self, open: &[bool]) -> (Vec<u32>, usize) {
        let mut rows = Vec::with_capacity(self.lines.len());
        let mut widest = (0, 0);
        let mut index = 0;
        while index < self.lines.len() {
            let line = self.lines[index];
            let width = (line.len as usize).min(SHOWN_BYTES) + 2 * usize::from(line.depth);
            if width > widest.1 {
                widest = (rows.len(), width);
            }
            rows.push(to_u32(index));
            index = match line.kind {
                LineKind::Group if !open.get(line.group as usize).copied().unwrap_or(true) => {
                    (self.groups[line.group as usize].end as usize).max(index + 1)
                }
                _ => index + 1,
            };
        }
        (rows, widest.0)
    }

    /// Every match of `query`, up to [`MAX_MATCHES`]. A query in lowercase
    /// matches any case; one with a capital letter matches exactly, as in
    /// Files' content search.
    #[must_use]
    pub fn find(&self, query: &str) -> Vec<Match> {
        let mut matches = Vec::new();
        if query.is_empty() {
            return matches;
        }
        let exact = query.chars().any(char::is_uppercase);
        let needle = query.as_bytes();
        for index in 0..self.lines.len() {
            let text = self.line(index).as_bytes();
            let mut at = 0;
            while let Some(found) = if exact {
                find_exact(&text[at..], needle)
            } else {
                find_ignore_case(&text[at..], needle)
            } {
                let start = at + found;
                at = start + needle.len();
                matches.push(Match {
                    line: to_u32(index),
                    start: to_u32(start),
                    end: to_u32(at),
                });
                if matches.len() == MAX_MATCHES {
                    return matches;
                }
            }
        }
        matches
    }

    /// The whole log as text, for copying and saving.
    #[must_use]
    pub fn full_text(&self) -> String {
        let mut out = String::with_capacity(self.text.len() + self.lines.len());
        for index in 0..self.lines.len() {
            out.push_str(self.line(index));
            out.push('\n');
        }
        out
    }
}

/// The first match of `query`'s rows at or after `line`, or the first one,
/// wrapping round.
#[must_use]
pub fn match_from(matches: &[Match], line: u32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let at = matches.partition_point(|m| m.line < line);
    Some(if at == matches.len() { 0 } else { at })
}

/// The matches in one line, as a range of `matches`.
#[must_use]
pub fn matches_in(matches: &[Match], line: u32) -> Range<usize> {
    let start = matches.partition_point(|m| m.line < line);
    let end = start + matches[start..].partition_point(|m| m.line == line);
    start..end
}

/// A count or offset as `u32`: lines and bytes are capped well below its
/// limit.
fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// How many lines `bytes` has, counting a last one with no newline.
fn count_lines(bytes: &[u8]) -> usize {
    #[allow(clippy::naive_bytecount, reason = "no crate for one count of a log")]
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    newlines + usize::from(bytes.last().is_some_and(|&b| b != b'\n'))
}

fn find_exact(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    let first = needle[0];
    let mut at = 0;
    while at + needle.len() <= hay.len() {
        let next = hay[at..=hay.len() - needle.len()]
            .iter()
            .position(|&b| b == first)?;
        at += next;
        if &hay[at..at + needle.len()] == needle {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The first place `needle` is in `hay`, ignoring ASCII case. Bytes outside
/// ASCII must match exactly, so a match always starts on a character.
fn find_ignore_case(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    let first = needle[0].to_ascii_lowercase();
    let upper = needle[0].to_ascii_uppercase();
    let last = hay.len() - needle.len();
    let mut at = 0;
    while at <= last {
        let next = hay[at..=last]
            .iter()
            .position(|&b| b == first || b == upper)?;
        at += next;
        if hay[at..at + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(at);
        }
        at += 1;
    }
    None
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Whether a cleaned line reads as an error, from the messages compilers,
/// test runners and tools print.
#[must_use]
pub fn reads_as_error(line: &str) -> bool {
    let trimmed = line.trim_start();
    starts_with_ignore_case(trimmed, "error")
        || starts_with_ignore_case(trimmed, "fatal:")
        || trimmed.starts_with("npm ERR!")
        || trimmed.starts_with("Traceback (most recent call last)")
        || line.contains("panicked at")
        || line.contains("FAILED")
        || line.contains("[ERROR]")
        || find_ignore_case(line.as_bytes(), b": error").is_some()
        || find_ignore_case(line.as_bytes(), b": fatal error").is_some()
}

fn reads_as_warning(line: &str) -> bool {
    let trimmed = line.trim_start();
    starts_with_ignore_case(trimmed, "warning:")
        || trimmed.starts_with("[WARNING]")
        || trimmed.starts_with("[WARN]")
}

/// The groups open while reading.
#[derive(Default)]
struct Builder {
    /// Open groups: their index, and their GitLab section name (empty for
    /// `##[group]`, which doesn't nest).
    stack: Vec<(u32, String)>,
    scratch: String,
    /// Whether the line before was an error, to find runs of them.
    after_error: bool,
}

impl Builder {
    fn push(&mut self, log: &mut JobLog, raw: &str) {
        // A carriage return redraws the line: only the last part shows.
        let shown = raw.rsplit('\r').next().unwrap_or(raw);
        // GitLab's sections: `section_start:<time>:<name>[options]\r` and
        // the header after it, or `section_end:<time>:<name>\r`. The
        // runner ends one section and starts the next on one line, so
        // every marker in the line counts, in order.
        if raw.contains("section_") {
            let mut start = None;
            let mut ended = false;
            for part in raw.split('\r') {
                if let Some(at) = part.find("section_end:") {
                    ended = true;
                    let name = section_name(&part[at..]);
                    if let Some(found) = self.stack.iter().rposition(|(_, open)| open == name) {
                        for _ in found..self.stack.len() {
                            self.close(log);
                        }
                    }
                } else if let Some(at) = part.find("section_start:") {
                    start = Some(&part[at..]);
                }
            }
            strip_ansi(shown, &mut self.scratch);
            if let Some(marker) = start {
                let name = section_name(marker);
                let header = if self.scratch.trim().is_empty() || shown.contains("section_start:") {
                    name.to_owned()
                } else {
                    std::mem::take(&mut self.scratch)
                };
                self.open(
                    log,
                    header,
                    name.to_owned(),
                    marker.contains("collapsed=true"),
                );
                return;
            }
            if ended && self.scratch.trim().is_empty() {
                return;
            }
        } else {
            strip_ansi(shown, &mut self.scratch);
        }
        let mut line = std::mem::take(&mut self.scratch);
        if let Some(at) = timestamp_len(&line) {
            line.drain(..at);
        }
        if line.starts_with("##[endgroup]") || line.starts_with("::endgroup::") {
            if self.stack.last().is_some_and(|(_, name)| name.is_empty()) {
                self.close(log);
            }
            self.scratch = line;
            return;
        }
        if let Some(rest) = line
            .strip_prefix("##[group]")
            .or_else(|| line.strip_prefix("::group::"))
        {
            let header = rest.to_owned();
            // `##[group]` doesn't nest: a new one ends the last.
            if self.stack.last().is_some_and(|(_, name)| name.is_empty()) {
                self.close(log);
            }
            self.open(log, header, String::new(), true);
            self.scratch = line;
            return;
        }
        let mut kind = None;
        let text: &str = if let Some(rest) = line.strip_prefix("##[") {
            // Azure's and GitHub's markers: `##[error]`, `##[warning]`,
            // `##[section]`, `##[command]`, `##[debug]`…
            match rest.split_once(']') {
                Some((name, rest)) if name.bytes().all(|b| b.is_ascii_lowercase()) => {
                    kind = match name {
                        "error" => Some(LineKind::Error),
                        "warning" => Some(LineKind::Warning),
                        _ => None,
                    };
                    rest
                }
                _ => &line,
            }
        } else if let Some(rest) = workflow_command(&line, "error") {
            kind = Some(LineKind::Error);
            rest
        } else if let Some(rest) =
            workflow_command(&line, "warning").or_else(|| workflow_command(&line, "notice"))
        {
            kind = Some(LineKind::Warning);
            rest
        } else {
            &line
        };
        let kind = kind.unwrap_or_else(|| {
            if reads_as_error(text) {
                LineKind::Error
            } else if reads_as_warning(text) {
                LineKind::Warning
            } else {
                LineKind::Plain
            }
        });
        let text = text.to_owned();
        self.add(log, &text, kind);
        line.clear();
        self.scratch = line;
    }

    fn add(&mut self, log: &mut JobLog, text: &str, kind: LineKind) {
        let index = to_u32(log.lines.len());
        let error = kind == LineKind::Error;
        if error && !self.after_error {
            log.errors.push(index);
        }
        self.after_error = error;
        if error {
            // A group with an error opens by itself.
            for (group, _) in &self.stack {
                log.groups[*group as usize].folded = false;
            }
        }
        log.lines.push(Line {
            start: to_u32(log.text.len()),
            len: to_u32(text.len()),
            group: self.stack.last().map_or(NONE, |(group, _)| *group),
            kind,
            depth: u8::try_from(self.stack.len()).unwrap_or(u8::MAX),
        });
        log.text.push_str(text);
    }

    fn open(&mut self, log: &mut JobLog, header: String, name: String, folded: bool) {
        let group = to_u32(log.groups.len());
        let index = to_u32(log.lines.len());
        log.groups.push(Group {
            header: index,
            end: index + 1,
            parent: self.stack.last().map_or(NONE, |(group, _)| *group),
            folded,
        });
        self.after_error = false;
        log.lines.push(Line {
            start: to_u32(log.text.len()),
            len: to_u32(header.len()),
            group,
            kind: LineKind::Group,
            depth: u8::try_from(self.stack.len()).unwrap_or(u8::MAX),
        });
        log.text.push_str(&header);
        self.stack.push((group, name));
    }

    fn close(&mut self, log: &mut JobLog) {
        if let Some((group, _)) = self.stack.pop() {
            log.groups[group as usize].end = to_u32(log.lines.len());
        }
    }

    fn finish(&mut self, log: &mut JobLog) {
        while !self.stack.is_empty() {
            self.close(log);
        }
    }
}

/// A GitLab section's name, from `section_start:<time>:<name>[options]`.
fn section_name(marker: &str) -> &str {
    let name = marker.splitn(3, ':').nth(2).unwrap_or_default();
    name.split('[')
        .next()
        .unwrap_or(name)
        .trim_end_matches('\u{1b}')
}

/// The message of a workflow command such as `::error::message` or
/// `::error file=a.rs,line=3::message`.
fn workflow_command<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.strip_prefix("::")?.strip_prefix(name)?;
    if let Some(message) = rest.strip_prefix("::") {
        return Some(message);
    }
    let rest = rest.strip_prefix(' ')?;
    rest.split_once("::").map(|(_, message)| message)
}

/// Writes `line` without terminal escape sequences, such as colours, to
/// `out`.
fn strip_ansi(line: &str, out: &mut String) {
    out.clear();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                // Parameters, then one final character, `@` to `~`.
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                // An operating system command, such as a link: up to a
                // bell or `ESC \`.
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

/// How long the timestamp GitHub starts each line with is, such as
/// `2026-12-01T09:00:01.1234567Z `, with its space.
fn timestamp_len(line: &str) -> Option<usize> {
    let (stamp, _) = line.split_once(' ')?;
    let bytes = stamp.as_bytes();
    (bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[10] == b'T'
        && stamp.ends_with('Z')
        && bytes[..4].iter().all(u8::is_ascii_digit))
    .then_some(stamp.len() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(log: &JobLog) -> Vec<(&str, LineKind)> {
        (0..log.len()).map(|i| (log.line(i), log.kind(i))).collect()
    }

    #[test]
    fn cleans_gitlab_sections_into_groups() {
        let text = "\u{1b}[0Ksection_start:1700000000:step_script\r\u{1b}[0K\u{1b}[36;1m$ cargo test\u{1b}[0;m\n\
                    thread 'main' panicked at src/lib.rs:4:5\n\
                    \u{1b}[0Ksection_end:1700000001:step_script\r\u{1b}[0K\n\
                    \u{1b}[0Ksection_start:1700000002:cache[collapsed=true]\r\u{1b}[0K\n\
                    Saving cache\n\
                    \u{1b}[0Ksection_end:1700000003:cache\r\u{1b}[0K\n\
                    fatal: not a git repository\n";
        let log = JobLog::parse(text);
        assert_eq!(
            lines(&log),
            [
                ("$ cargo test", LineKind::Group),
                ("thread 'main' panicked at src/lib.rs:4:5", LineKind::Error),
                ("cache", LineKind::Group),
                ("Saving cache", LineKind::Plain),
                ("fatal: not a git repository", LineKind::Error),
            ]
        );
        assert_eq!(
            log.groups(),
            [
                Group {
                    header: 0,
                    end: 2,
                    parent: NONE,
                    folded: false
                },
                Group {
                    header: 2,
                    end: 4,
                    parent: NONE,
                    folded: true
                },
            ]
        );
        assert_eq!(log.errors(), [1, 4]);
        assert_eq!(log.depth(1), 1);
        assert_eq!(log.depth(4), 0);
    }

    #[test]
    fn folds_github_groups_unless_they_hold_an_error() {
        let text = "2026-12-08T21:58:01.1234567Z ##[group]Run actions/checkout@v4\n\
                    2026-12-08T21:58:01.2234567Z with:\n\
                    2026-12-08T21:58:01.3234567Z ##[endgroup]\n\
                    2026-12-08T21:58:02.1234567Z ##[group]Run cargo build\n\
                    2026-12-08T21:58:02.2234567Z error[E0308]: mismatched types\n\
                    2026-12-08T21:58:02.3234567Z  --> src/main.rs:3:5\n\
                    2026-12-08T21:58:02.4234567Z ##[endgroup]\n\
                    2026-12-08T21:58:03.1234567Z ##[error]Process completed with exit code 101.\n\
                    2026-12-08T21:58:03.1234567Z ##[warning]Node 16 is deprecated\n";
        let log = JobLog::parse(text);
        assert_eq!(
            lines(&log),
            [
                ("Run actions/checkout@v4", LineKind::Group),
                ("with:", LineKind::Plain),
                ("Run cargo build", LineKind::Group),
                ("error[E0308]: mismatched types", LineKind::Error),
                (" --> src/main.rs:3:5", LineKind::Plain),
                ("Process completed with exit code 101.", LineKind::Error),
                ("Node 16 is deprecated", LineKind::Warning),
            ]
        );
        let open = log.initial_open();
        assert_eq!(open, [false, true]);
        let (rows, widest) = log.visible_rows(&open);
        assert_eq!(rows, [0, 2, 3, 4, 5, 6]);
        assert_eq!(
            log.line(rows[widest] as usize),
            "Process completed with exit code 101."
        );
        let (rows, _) = log.visible_rows(&[false, false]);
        assert_eq!(rows, [0, 2, 5, 6]);
        assert_eq!(log.enclosing(3).collect::<Vec<_>>(), [1]);
        assert_eq!(log.enclosing(2).count(), 0);
        assert_eq!(log.group_at(2), Some(1));
        assert_eq!(log.errors(), [3, 5]);
    }

    #[test]
    fn reads_gitea_runner_and_workflow_commands() {
        let text = "2026-12-08T21:58:01.1234567Z ::group::Run pytest -q\n\
                    2026-12-08T21:58:02.1234567Z 1 failed, 14 passed in 0.42s\n\
                    2026-12-08T21:58:03.1234567Z ::endgroup::\n\
                    ::error file=app.py,line=3::Expected 2, got 3\n\
                    ::warning::Slow test\n\
                    2026-12-08T21:58:04.1234567Z ::error::Process completed with exit code 1.\n";
        let log = JobLog::parse(text);
        assert_eq!(
            lines(&log),
            [
                ("Run pytest -q", LineKind::Group),
                ("1 failed, 14 passed in 0.42s", LineKind::Plain),
                ("Expected 2, got 3", LineKind::Error),
                ("Slow test", LineKind::Warning),
                ("Process completed with exit code 1.", LineKind::Error),
            ]
        );
        // Two runs of errors.
        assert_eq!(log.errors(), [2, 4]);
    }

    #[test]
    fn knows_common_error_lines() {
        for line in [
            "error: could not compile `app`",
            "Error: Cannot find module 'x'",
            "src/main.c:3:5: error: expected ';'",
            "src/a.ts(3,5): error TS2322: Type 'string'",
            "test tests::adds ... FAILED",
            "thread 'main' panicked at src/lib.rs:4:5:",
            "npm ERR! code 1",
            "[ERROR] Failed to execute goal",
            "ERROR: Job failed: exit code 1",
            "Traceback (most recent call last):",
            "fatal: could not read Username",
        ] {
            assert!(reads_as_error(line), "{line}");
        }
        for line in [
            "Compiling app v0.1.0",
            "test result: ok. 3 passed; 0 failed",
            "running 3 tests",
            "Finished `dev` profile",
        ] {
            assert!(!reads_as_error(line), "{line}");
        }
    }

    #[test]
    fn finds_matches_in_any_case_unless_capitalised() {
        let log = JobLog::parse("Compiling app\nerror: x\nThe ERROR is here, error\n");
        let found = log.find("error");
        assert_eq!(
            found,
            [
                Match {
                    line: 1,
                    start: 0,
                    end: 5
                },
                Match {
                    line: 2,
                    start: 4,
                    end: 9
                },
                Match {
                    line: 2,
                    start: 19,
                    end: 24
                },
            ]
        );
        assert_eq!(
            log.find("ERROR"),
            [Match {
                line: 2,
                start: 4,
                end: 9
            }]
        );
        assert_eq!(log.find(""), []);
        assert_eq!(log.find("missing"), []);
        assert_eq!(matches_in(&found, 2), 1..3);
        assert_eq!(matches_in(&found, 0), 0..0);
        assert_eq!(match_from(&found, 2), Some(1));
        // Past the last match, it wraps round.
        assert_eq!(match_from(&found, 3), Some(0));
        // Non-ASCII text matches exactly and keeps character boundaries.
        let log = JobLog::parse("café ✓ Café\n");
        assert_eq!(
            log.find("é ✓"),
            [Match {
                line: 0,
                start: 3,
                end: 9
            }]
        );
    }

    #[test]
    fn keeps_the_last_lines_of_a_long_log() {
        let mut text = String::new();
        for n in 0..MAX_LINES + 5 {
            text.push_str("line ");
            text.push_str(&n.to_string());
            text.push('\n');
        }
        let log = JobLog::parse(&text);
        assert_eq!(log.len(), MAX_LINES);
        assert_eq!(log.dropped(), 5);
        assert_eq!(log.line(0), "line 5");
        assert_eq!(log.line(MAX_LINES - 1), format!("line {}", MAX_LINES + 4));
        let full = log.full_text();
        assert!(full.starts_with("line 5\nline 6\n"));
        assert_eq!(full.lines().count(), MAX_LINES);
    }

    #[test]
    fn a_gitlab_section_ends_and_the_next_starts_on_one_line() {
        let text = "\u{1b}[0Ksection_start:1:prepare\r\u{1b}[0K\u{1b}[36;1mPreparing\u{1b}[0;m\n\
                    Using Docker\n\
                    \u{1b}[0Ksection_end:2:prepare\r\u{1b}[0K\u{1b}[0Ksection_start:2:script\r\u{1b}[0K\u{1b}[36;1mRunning\u{1b}[0;m\n\
                    $ make\n\
                    \u{1b}[0Ksection_end:3:script\r\u{1b}[0K\u{1b}[31;1mERROR: Job failed\u{1b}[0;m\n";
        let log = JobLog::parse(text);
        assert_eq!(
            lines(&log),
            [
                ("Preparing", LineKind::Group),
                ("Using Docker", LineKind::Plain),
                ("Running", LineKind::Group),
                ("$ make", LineKind::Plain),
                ("ERROR: Job failed", LineKind::Error),
            ]
        );
        let groups: Vec<_> = log.groups().iter().map(|g| (g.header, g.end)).collect();
        assert_eq!(groups, [(0, 2), (2, 4)]);
        assert_eq!((log.depth(2), log.depth(3), log.depth(4)), (0, 1, 0));
    }

    #[test]
    fn drops_the_byte_order_mark_links_and_any_escape_sequence() {
        let log = JobLog::parse(
            "\u{feff}2026-12-08T21:58:01.1234567Z a\u{1b}[200~b\n\
             \u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{7} é\n",
        );
        assert_eq!(
            lines(&log),
            [("ab", LineKind::Plain), ("link é", LineKind::Plain)]
        );
    }

    #[test]
    fn an_end_with_no_start_is_dropped() {
        let log = JobLog::parse("##[endgroup]\nok\n\u{1b}[0Ksection_end:1:x\r\u{1b}[0K\n");
        assert_eq!(lines(&log), [("ok", LineKind::Plain)]);
        assert_eq!(log.groups(), []);
    }
}
