//! Line endings: which a file uses, converting a file between them, and
//! whether a patch changes nothing but them.

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

/// The line endings of a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEndings {
    /// `\n` only, as on macOS and Linux.
    Lf,
    /// `\r\n` only, as on Windows.
    Crlf,
    /// Both.
    Mixed,
}

impl LineEndings {
    /// A short name, such as "LF".
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
            Self::Mixed => "mixed",
        }
    }

    /// Reads the endings of `text`. `None` for text with no line break, or
    /// bytes that look binary (a NUL byte).
    #[must_use]
    pub fn of(text: &[u8]) -> Option<Self> {
        if text.contains(&0) {
            return None;
        }
        let (mut lf, mut crlf) = (false, false);
        for (index, byte) in text.iter().enumerate() {
            if *byte == b'\n' {
                if index > 0 && text[index - 1] == b'\r' {
                    crlf = true;
                } else {
                    lf = true;
                }
            }
        }
        match (lf, crlf) {
            (true, true) => Some(Self::Mixed),
            (true, false) => Some(Self::Lf),
            (false, true) => Some(Self::Crlf),
            (false, false) => None,
        }
    }
}

/// How much of a file [`line_endings_of_file`] reads.
const SAMPLE: u64 = 64 * 1024;

/// The line endings of the file at `path`, from its first 64 KB. `None`
/// when it can't be read, has no line break there, or looks binary.
#[must_use]
pub fn line_endings_of_file(path: &Path) -> Option<LineEndings> {
    use std::io::Read as _;
    let mut text = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(SAMPLE)
        .read_to_end(&mut text)
        .ok()?;
    LineEndings::of(&text)
}

/// Rewrites `text` with every line ending as `to`, which is LF or CRLF.
#[must_use]
pub fn convert_line_endings(text: &[u8], to: LineEndings) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len() + text.len() / 32);
    for (index, byte) in text.iter().enumerate() {
        match byte {
            b'\r' if text.get(index + 1) == Some(&b'\n') => {}
            b'\n' => {
                if to == LineEndings::Crlf {
                    output.push(b'\r');
                }
                output.push(b'\n');
            }
            other => output.push(*other),
        }
    }
    output
}

impl Repository {
    /// Rewrites the files at `paths` with LF or CRLF line endings, keeping
    /// their permissions. Files that look binary or are already right are
    /// left alone. Returns how many files changed.
    ///
    /// # Errors
    /// Refuses `Mixed` as a target; fails when a file can't be read or
    /// written.
    pub fn set_line_endings(&self, paths: &[PathBuf], to: LineEndings) -> Result<usize> {
        if to == LineEndings::Mixed {
            return Err(Error::Refused("Pick LF or CRLF.".into()));
        }
        let mut changed = 0;
        for path in paths {
            let full = self.root().join(path);
            let io = |source| Error::Io {
                path: full.clone(),
                source,
            };
            if !full.symlink_metadata().map_err(io)?.is_file() {
                continue;
            }
            let text = std::fs::read(&full).map_err(io)?;
            if text.contains(&0) || LineEndings::of(&text).is_none_or(|now| now == to) {
                continue;
            }
            // Written in place, so the file keeps its permissions.
            std::fs::write(&full, convert_line_endings(&text, to)).map_err(io)?;
            changed += 1;
        }
        Ok(changed)
    }
}

/// When a one-file patch changes only line endings, the endings before and
/// after (each `None` when that side had no break in the patch). Every
/// removed line must match its added line once a trailing `\r` is dropped.
#[must_use]
pub fn line_ending_only_change(patch: &str) -> Option<(Option<LineEndings>, Option<LineEndings>)> {
    let mut removed: Vec<&str> = Vec::new();
    let mut added: Vec<&str> = Vec::new();
    let mut in_hunk = false;
    let mut hunks = 0;
    for line in patch.split('\n') {
        if line.starts_with("@@") {
            in_hunk = true;
            hunks += 1;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with("diff --git ") {
            // A second file.
            return None;
        }
        if let Some(rest) = line.strip_prefix('-') {
            removed.push(rest);
        } else if let Some(rest) = line.strip_prefix('+') {
            added.push(rest);
        }
    }
    if hunks == 0 || removed.is_empty() || removed.len() != added.len() {
        return None;
    }
    let bare = |line: &str| line.strip_suffix('\r').unwrap_or(line).to_owned();
    if removed.iter().zip(&added).any(|(a, b)| bare(a) != bare(b)) {
        return None;
    }
    let endings = |lines: &[&str]| {
        let crlf = lines.iter().filter(|line| line.ends_with('\r')).count();
        match crlf {
            0 => LineEndings::Lf,
            n if n == lines.len() => LineEndings::Crlf,
            _ => LineEndings::Mixed,
        }
    };
    let (before, after) = (endings(&removed), endings(&added));
    (before != after || removed != added).then_some((Some(before), Some(after)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_endings() {
        assert_eq!(LineEndings::of(b"a\nb\n"), Some(LineEndings::Lf));
        assert_eq!(LineEndings::of(b"a\r\nb\r\n"), Some(LineEndings::Crlf));
        assert_eq!(LineEndings::of(b"a\r\nb\n"), Some(LineEndings::Mixed));
        assert_eq!(LineEndings::of(b"one line"), None);
        assert_eq!(LineEndings::of(b"a\0\n"), None);
    }

    #[test]
    fn converts_both_ways() {
        assert_eq!(
            convert_line_endings(b"a\r\nb\nc", LineEndings::Lf),
            b"a\nb\nc"
        );
        assert_eq!(
            convert_line_endings(b"a\r\nb\nc\r", LineEndings::Crlf),
            b"a\r\nb\r\nc\r"
        );
    }

    #[test]
    fn spots_a_patch_that_only_changes_endings() {
        let patch = "diff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n-one\r\n-two\r\n+one\n+two\n";
        assert_eq!(
            line_ending_only_change(patch),
            Some((Some(LineEndings::Crlf), Some(LineEndings::Lf)))
        );
        let edited = patch.replace("+two", "+too");
        assert_eq!(line_ending_only_change(&edited), None);
        let mixed = "@@ -1,2 +1,2 @@\n-one\n-two\r\n+one\n+two\n";
        assert_eq!(
            line_ending_only_change(mixed),
            Some((Some(LineEndings::Mixed), Some(LineEndings::Lf)))
        );
    }
}
