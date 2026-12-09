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
            Self::Mixed => "Mixed",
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

/// Rewrites `text` with every line ending as `to`, which is LF or CRLF. A
/// run of `\r` before a `\n` is part of its line ending.
#[must_use]
pub fn convert_line_endings(text: &[u8], to: LineEndings) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len() + text.len() / 32);
    let mut pending_cr = 0;
    for byte in text {
        match byte {
            b'\r' => pending_cr += 1,
            b'\n' => {
                pending_cr = 0;
                if to == LineEndings::Crlf {
                    output.push(b'\r');
                }
                output.push(b'\n');
            }
            other => {
                output.extend(std::iter::repeat_n(b'\r', pending_cr));
                pending_cr = 0;
                output.push(*other);
            }
        }
    }
    output.extend(std::iter::repeat_n(b'\r', pending_cr));
    output
}

impl Repository {
    /// Rewrites the files at `paths` with LF or CRLF line endings. Each file
    /// is written to a temporary file beside it, with its permissions, and
    /// then renamed over it, so a failure never leaves a file cut short.
    /// Files that look binary, are Git LFS pointers or already use `to` are
    /// left alone, and so are files whose endings Git sets itself (a `text`
    /// or `eol` attribute, or `core.autocrlf`), where a change on disk would
    /// vanish when committed. Returns how many files changed.
    ///
    /// # Errors
    /// Refuses `Mixed` as a target, and refuses when no file needed or
    /// allowed a change, saying why; fails when a file can't be read or
    /// written.
    pub fn set_line_endings(&self, paths: &[PathBuf], to: LineEndings) -> Result<usize> {
        if to == LineEndings::Mixed {
            return Err(Error::Refused("Pick LF or CRLF.".into()));
        }
        let managed = self.endings_managed_by_git(paths)?;
        let (mut changed, mut skipped_managed) = (0, 0);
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
            if text.contains(&0)
                || std::str::from_utf8(&text)
                    .is_ok_and(|text| crate::parse_lfs_pointer(text).is_some())
                || LineEndings::of(&text).is_none_or(|now| now == to)
            {
                continue;
            }
            if managed.contains(path) {
                skipped_managed += 1;
                continue;
            }
            replace_file(&full, &convert_line_endings(&text, to)).map_err(io)?;
            changed += 1;
        }
        match (changed, skipped_managed) {
            (0, 0) => Err(Error::Refused(format!(
                "Nothing to change: the text already uses {} line endings.",
                to.name()
            ))),
            (0, _) => Err(Error::Refused(
                "Git sets these line endings itself, from .gitattributes or core.autocrlf, so a change on disk would vanish when committed."
                    .into(),
            )),
            _ => Ok(changed),
        }
    }

    /// The paths whose line endings Git converts when it stores them: a
    /// `text` (set or auto) or `eol` attribute, or `core.autocrlf` on with
    /// `text` not unset.
    fn endings_managed_by_git(&self, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let git = self.git();
        let autocrlf = git
            .run_unchecked(&git.command(["config", "core.autocrlf"]).cwd(self.root()))
            .map(|output| output.stdout_lossy().trim().to_ascii_lowercase())
            .is_ok_and(|value| matches!(value.as_str(), "true" | "input" | "yes" | "on" | "1"));
        let mut args: Vec<std::ffi::OsString> = vec![
            "check-attr".into(),
            "-z".into(),
            "text".into(),
            "eol".into(),
            "--".into(),
        ];
        args.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        let output = git.run(&git.command(args).cwd(self.root()))?;
        Ok(parse_managed(&output.stdout, autocrlf))
    }
}

/// Writes `bytes` over the file at `path` by way of a temporary file in the
/// same folder, keeping the file's permissions.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.bonsai-{}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::set_permissions(&temporary, std::fs::metadata(path)?.permissions())?;
        std::fs::rename(&temporary, path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// The paths in `check-attr -z text eol` output whose endings Git manages.
fn parse_managed(output: &[u8], autocrlf: bool) -> Vec<PathBuf> {
    let fields: Vec<&[u8]> = output.split(|byte| *byte == 0).collect();
    let mut managed: Vec<PathBuf> = Vec::new();
    for [path, attribute, value] in fields.as_chunks::<3>().0 {
        let text_on = *attribute == b"text" && matches!(*value, b"set" | b"auto");
        let eol_set = *attribute == b"eol" && *value != b"unspecified" && *value != b"unset";
        let auto = *attribute == b"text" && *value == b"unspecified" && autocrlf;
        if text_on || eol_set || auto {
            let path = crate::path::path_from_bytes(path);
            if !managed.contains(&path) {
                managed.push(path);
            }
        }
    }
    managed
}

/// When a one-file patch changes only line endings, the endings before and
/// after. Each run of removed lines must be followed by as many added lines,
/// each the same as its removed line once trailing `\r`s are dropped. A
/// patch that touches a missing final newline, or isn't a plain one-file
/// patch, never qualifies.
#[must_use]
pub fn line_ending_only_change(patch: &str) -> Option<(LineEndings, LineEndings)> {
    let mut removed: Vec<&str> = Vec::new();
    let mut added: Vec<&str> = Vec::new();
    // Whether the current run has reached its added lines.
    let mut adding = false;
    let mut in_hunk = false;
    let mut hunks = 0;
    let close_run = |removed: &Vec<&str>, added: &Vec<&str>| removed.len() == added.len();
    for line in patch.split('\n') {
        if line.starts_with("@@@") {
            return None;
        }
        if line.starts_with("@@ ") {
            if !close_run(&removed, &added) {
                return None;
            }
            in_hunk = true;
            hunks += 1;
            adding = false;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with("diff --git ") || line.starts_with('\\') {
            // A second file, or a missing final newline.
            return None;
        }
        if let Some(rest) = line.strip_prefix('-') {
            if adding {
                return None;
            }
            removed.push(rest);
        } else if let Some(rest) = line.strip_prefix('+') {
            adding = true;
            added.push(rest);
            if added.len() > removed.len() {
                return None;
            }
        } else {
            // Context, or the empty piece after the last newline.
            if !close_run(&removed, &added) {
                return None;
            }
            adding = false;
        }
    }
    if hunks == 0 || removed.is_empty() || removed.len() != added.len() {
        return None;
    }
    let bare = |line: &str| line.trim_end_matches('\r').to_owned();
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
    (removed != added).then_some((before, after))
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
        assert_eq!(convert_line_endings(b"a\r\r\nb", LineEndings::Lf), b"a\nb");
        assert_eq!(convert_line_endings(b"a\rb", LineEndings::Lf), b"a\rb");
    }

    #[test]
    fn spots_a_patch_that_only_changes_endings() {
        let patch = "diff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n-one\r\n-two\r\n+one\n+two\n";
        assert_eq!(
            line_ending_only_change(patch),
            Some((LineEndings::Crlf, LineEndings::Lf))
        );
        let edited = patch.replace("+two", "+too");
        assert_eq!(line_ending_only_change(&edited), None);
        let mixed = "@@ -1,2 +1,2 @@\n-one\n-two\r\n+one\n+two\n";
        assert_eq!(
            line_ending_only_change(mixed),
            Some((LineEndings::Mixed, LineEndings::Lf))
        );
        // A line moved elsewhere isn't the same text.
        let moved = "@@ -1,3 +1,3 @@\n-a\r\n b\n+a\n c\n";
        assert_eq!(line_ending_only_change(moved), None);
        // A missing final newline changes the text.
        let final_newline = "@@ -1 +1 @@\n-a\r\n\\ No newline at end of file\n+a\n";
        assert_eq!(line_ending_only_change(final_newline), None);
        // Two hunks, each an ending change.
        let two = "@@ -1 +1 @@\n-a\r\n+a\n@@ -9 +9 @@\n-z\r\n+z\n";
        assert_eq!(
            line_ending_only_change(two),
            Some((LineEndings::Crlf, LineEndings::Lf))
        );
        assert_eq!(
            line_ending_only_change("@@@ -1 -1 +1 @@@\n--a\r\n++a\n"),
            None
        );
    }

    #[test]
    fn reads_which_files_git_manages() {
        let output = b"a.txt\0text\0auto\0a.txt\0eol\0unspecified\0b.bat\0text\0unspecified\0b.bat\0eol\0crlf\0c.md\0text\0unspecified\0c.md\0eol\0unspecified\0d.bin\0text\0unset\0d.bin\0eol\0unspecified\0";
        assert_eq!(
            parse_managed(output, false),
            ["a.txt", "b.bat"].map(PathBuf::from)
        );
        assert_eq!(
            parse_managed(output, true),
            ["a.txt", "b.bat", "c.md"].map(PathBuf::from)
        );
    }
}
