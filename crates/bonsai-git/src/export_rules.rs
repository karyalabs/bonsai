//! Export Rules: the `.gitattributes` lines that decide what an exported
//! archive leaves out (`export-ignore`) and which files get version
//! details filled in (`export-subst`). `git archive`, and the source
//! archives hosts offer for download, follow them.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use crate::{Error, Repository, Result};

/// What a rule does to an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExportRuleKind {
    /// `export-ignore`: left out.
    LeaveOut,
    /// `export-subst`: `$Format:…$` placeholders filled in.
    FillIn,
}

impl ExportRuleKind {
    #[must_use]
    pub fn attribute(self) -> &'static str {
        match self {
            Self::LeaveOut => "export-ignore",
            Self::FillIn => "export-subst",
        }
    }
}

/// One `export-ignore` or `export-subst` on a line of a `.gitattributes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportRule {
    /// The attributes file, from the repository's top.
    pub file: String,
    /// Its line, from 1.
    pub line: usize,
    pub pattern: String,
    pub kind: ExportRuleKind,
}

/// The export rules, and what they do to an export of the staged files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportRules {
    pub rules: Vec<ExportRule>,
    /// Files staged.
    pub files: usize,
    /// Staged files an export leaves out.
    pub left_out: Vec<String>,
    /// Staged files whose placeholders are filled in.
    pub filled_in: Vec<String>,
    /// Staged files with a `$Format:` placeholder that no rule fills in.
    pub placeholders: Vec<String>,
    /// Top-level files and folders often left out of a release, present
    /// here and not yet left out.
    pub suggestions: Vec<String>,
    /// Some `.gitattributes` differs from the last commit, so exports
    /// don't follow it yet.
    pub uncommitted: bool,
    /// A linked `.gitattributes` was skipped, as Git skips it.
    pub skipped_links: bool,
}

/// Names often left out of a source archive: CI, editor and test setup.
pub const USUALLY_LEFT_OUT: &[&str] = &[
    ".github",
    ".gitlab-ci.yml",
    ".gitattributes",
    ".gitignore",
    ".editorconfig",
    ".vscode",
    ".devcontainer",
    ".circleci",
    "tests",
    "test",
    "spec",
];

/// A `.gitattributes` line, read: its pattern (unquoted), and each
/// attribute with its byte span in the line.
#[derive(Debug, PartialEq, Eq)]
struct Line<'a> {
    pattern: String,
    attributes: Vec<(&'a str, std::ops::Range<usize>)>,
}

/// Undoes Git's C-style quoting of the pattern whose opening quote is at
/// `start`: the pattern, and the byte just past its closing quote.
fn unquote(line: &str, start: usize) -> Option<(String, usize)> {
    let bytes = line.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut ix = start + 1;
    while ix < bytes.len() {
        match bytes[ix] {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), ix + 1)),
            b'\\' => {
                let next = *bytes.get(ix + 1)?;
                ix += 2;
                match next {
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'v' => out.push(11),
                    b'0'..=b'3' => {
                        let digits = bytes.get(ix - 1..ix + 2)?;
                        if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                            return None;
                        }
                        out.push(
                            (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0'),
                        );
                        ix += 2;
                    }
                    b'"' | b'\\' => out.push(next),
                    // Git can't read it quoted either, and reads it as is.
                    _ => return None,
                }
            }
            other => {
                out.push(other);
                ix += 1;
            }
        }
    }
    None
}

/// Reads a `.gitattributes` line; `None` for a blank line, a comment, a
/// macro, or a quoted pattern Git couldn't read either.
fn parse_line(line: &str) -> Option<Line<'_>> {
    let start = line.len() - line.trim_start().len();
    let rest = &line[start..];
    if rest.trim().is_empty() || rest.starts_with('#') || rest.starts_with("[attr]") {
        return None;
    }
    let quoted = rest
        .starts_with('"')
        .then(|| unquote(line, start))
        .flatten();
    let (pattern, mut at) = if let Some(quoted) = quoted {
        quoted
    } else {
        let end = rest
            .find(char::is_whitespace)
            .map_or(line.len(), |end| start + end);
        (line[start..end].to_owned(), end)
    };
    let mut attributes = Vec::new();
    while at < line.len() {
        let tail = &line[at..];
        at += tail.len() - tail.trim_start().len();
        if at >= line.len() {
            break;
        }
        let end = line[at..]
            .find(char::is_whitespace)
            .map_or(line.len(), |end| at + end);
        attributes.push((&line[at..end], at..end));
        at = end;
    }
    Some(Line {
        pattern,
        attributes,
    })
}

/// `pattern` written for a `.gitattributes` line: quoted when it has
/// spaces, quotes or backslashes.
#[must_use]
pub fn attribute_pattern(pattern: &str) -> String {
    if pattern.contains(char::is_whitespace) || pattern.contains(['"', '\\']) {
        let mut quoted = String::from("\"");
        for c in pattern.chars() {
            match c {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\t' => quoted.push_str("\\t"),
                '\n' => quoted.push_str("\\n"),
                other => quoted.push(other),
            }
        }
        quoted.push('"');
        quoted
    } else {
        pattern.to_owned()
    }
}

/// `path` as a pattern matching only itself: anchored at the top, with
/// glob characters escaped.
#[must_use]
pub fn literal_pattern(path: &str) -> String {
    let mut out = String::from("/");
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Why a typed pattern can't be a rule, if it can't.
fn refuse_pattern(pattern: &str) -> Option<&'static str> {
    if pattern.is_empty() {
        Some("Type a file, folder or pattern.")
    } else if pattern.starts_with('!') {
        Some("Git doesn't allow patterns starting with ! in .gitattributes.")
    } else if pattern.starts_with('#') || pattern.starts_with("[attr]") {
        Some("That would be a comment or a macro, not a rule. Leave out the # or [attr].")
    } else if pattern.starts_with("./") || pattern.starts_with("../") || pattern.contains("/../") {
        Some("Patterns start from the repository's top: leave out ./ and ../.")
    } else {
        None
    }
}

impl Repository {
    /// The export rules in every tracked `.gitattributes`, and what they
    /// would do to an export of the staged files once committed (the
    /// rules as they are in the work tree).
    ///
    /// # Errors
    /// When Git can't list the files or an attributes file can't be read.
    pub fn export_rules(&self) -> Result<ExportRules> {
        let git = self.git();
        let listed = git.run(&git.command(["ls-files", "-z", "--cached"]).cwd(self.root()))?;
        // Conflicted files are listed once per side.
        let mut files: Vec<String> = listed
            .stdout
            .split(|&b| b == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        files.dedup();
        let staged: HashSet<&str> = files.iter().map(String::as_str).collect();
        let mut rules = Vec::new();
        // Untracked ones count too: Git reads every one in the work tree.
        let found = git.run(
            &git.command([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
                ":(glob)**/.gitattributes",
            ])
            .cwd(self.root()),
        )?;
        let mut attribute_files: Vec<String> = found
            .stdout
            .split(|&b| b == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        attribute_files.dedup();
        let root_file = ".gitattributes".to_owned();
        if !attribute_files.contains(&root_file) {
            attribute_files.insert(0, root_file);
        }
        let mut skipped_links = false;
        for file in &attribute_files {
            let path = self.root().join(file);
            // Git doesn't follow a linked attributes file in the tree.
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    skipped_links = true;
                    continue;
                }
                Ok(meta) if meta.is_file() => {}
                _ => continue,
            }
            let text = read_or_empty(&path)?;
            for (ix, line) in text.lines().enumerate() {
                let line = if ix == 0 {
                    line.trim_start_matches('\u{feff}')
                } else {
                    line
                };
                let Some(parsed) = parse_line(line) else {
                    continue;
                };
                // Git skips negative patterns, and lines this long.
                if parsed.pattern.starts_with('!') || line.len() >= 2048 {
                    continue;
                }
                for kind in [ExportRuleKind::LeaveOut, ExportRuleKind::FillIn] {
                    if parsed
                        .attributes
                        .iter()
                        .any(|(attribute, _)| *attribute == kind.attribute())
                    {
                        rules.push(ExportRule {
                            file: file.clone(),
                            line: ix + 1,
                            pattern: parsed.pattern.clone(),
                            kind,
                        });
                    }
                }
            }
        }
        // A folder left out takes its files with it, so folders are
        // checked too.
        let folders: BTreeSet<&str> = files
            .iter()
            .flat_map(|path| path.match_indices('/').map(move |(at, _)| &path[..at]))
            .collect();
        // Git archive checks a folder as `folder/`, so a rule written for
        // folders only (`tests/`) matches it.
        let mut input = String::new();
        for folder in &folders {
            input.push_str(folder);
            input.push_str("/\0");
        }
        for path in &files {
            input.push_str(path);
            input.push('\0');
        }
        let checked = git.run(
            &git.command([
                "check-attr",
                "--stdin",
                "-z",
                "export-ignore",
                "export-subst",
            ])
            .stdin(input.into_bytes())
            .cwd(self.root()),
        )?;
        let mut ignored: HashSet<String> = HashSet::new();
        let mut subst: HashSet<String> = HashSet::new();
        let mut fields = checked.stdout.split(|&b| b == 0);
        while let (Some(path), Some(attribute), Some(value)) =
            (fields.next(), fields.next(), fields.next())
        {
            if value != b"set" {
                continue;
            }
            let path = String::from_utf8_lossy(path);
            let path = path.strip_suffix('/').unwrap_or(&path).to_owned();
            match attribute {
                b"export-ignore" => {
                    ignored.insert(path);
                }
                b"export-subst" => {
                    subst.insert(path);
                }
                _ => {}
            }
        }
        let left_out_path = |path: &str| {
            ignored.contains(path)
                || path
                    .match_indices('/')
                    .any(|(at, _)| ignored.contains(&path[..at]))
        };
        let left_out: Vec<String> = files
            .iter()
            .filter(|path| left_out_path(path))
            .cloned()
            .collect();
        let filled_in: Vec<String> = files
            .iter()
            .filter(|path| subst.contains(*path) && !left_out_path(path))
            .cloned()
            .collect();
        // The work tree, not the staged blobs, so a partial clone fetches
        // nothing; only a whole placeholder counts.
        let grep = git.run_unchecked(
            &git.command([
                "grep",
                "--no-recurse-submodules",
                "-l",
                "-z",
                "-I",
                "-E",
                "\\$Format:[^$]*\\$",
            ])
            .cwd(self.root()),
        )?;
        if grep.status.code().is_none_or(|code| code > 1) {
            return Err(Error::Failed {
                record: Box::new(grep.record),
            });
        }
        let placeholders: Vec<String> = grep
            .stdout
            .split(|&b| b == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .filter(|path| {
                staged.contains(path.as_str()) && !subst.contains(path) && !left_out_path(path)
            })
            .collect();
        let top: HashSet<&str> = files
            .iter()
            .map(|path| path.split('/').next().unwrap_or(path))
            .collect();
        let suggestions = USUALLY_LEFT_OUT
            .iter()
            .filter(|name| top.contains(**name) && !left_out_path(name))
            .map(|name| (*name).to_owned())
            .collect();
        let status = git.run(
            &git.command([
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=all",
                "--",
                ":(glob).gitattributes",
                ":(glob)**/.gitattributes",
            ])
            .cwd(self.root()),
        )?;
        let uncommitted = !status.stdout.is_empty();
        Ok(ExportRules {
            uncommitted,
            skipped_links,
            rules,
            files: files.len(),
            left_out,
            filled_in,
            placeholders,
            suggestions,
        })
    }

    /// Adds a rule for `pattern` to the top `.gitattributes`, creating it
    /// if needed. The change is left for the user to commit.
    ///
    /// # Errors
    /// When the pattern is empty, or the file can't be read or written.
    pub fn add_export_rule(&self, pattern: &str, kind: ExportRuleKind) -> Result<()> {
        let typed = pattern.trim();
        if let Some(why) = refuse_pattern(typed) {
            return Err(Error::Refused(why.to_owned()));
        }
        let path = self.writable_attributes(".gitattributes")?;
        let git = self.git();
        let ignored = git.run_unchecked(
            &git.command(["check-ignore", "-q", "--", ".gitattributes"])
                .cwd(self.root()),
        )?;
        if ignored.status.success() {
            return Err(Error::Refused(
                ".gitattributes is ignored here, so rules in it would never be committed. Take it out of .gitignore first.".to_owned(),
            ));
        }
        // Kept as bytes: a line that isn't UTF-8 is written back as it was.
        let mut bytes = read_bytes_or_empty(&path)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let exists = text.trim_start_matches('\u{feff}').lines().any(|line| {
            parse_line(line).is_some_and(|line| {
                line.pattern == typed
                    && line
                        .attributes
                        .iter()
                        .any(|(attribute, _)| *attribute == kind.attribute())
            })
        });
        if exists {
            return Ok(());
        }
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            bytes.extend_from_slice(ending.as_bytes());
        }
        bytes.extend_from_slice(attribute_pattern(typed).as_bytes());
        bytes.push(b' ');
        bytes.extend_from_slice(kind.attribute().as_bytes());
        bytes.extend_from_slice(ending.as_bytes());
        write_whole(&path, &bytes)
    }

    /// The attributes file at `file` (from the top), refusing a link:
    /// Git doesn't follow one, and writing would replace it.
    fn writable_attributes(&self, file: &str) -> Result<std::path::PathBuf> {
        let path = self.root().join(file);
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(Error::Refused(format!(
                "{file} is a link, which Git doesn't follow. Make it a regular file first."
            )));
        }
        Ok(path)
    }

    /// Takes `rule` off its line, keeping the rest of the line as it was;
    /// the line goes when nothing else is on it.
    ///
    /// # Errors
    /// When the file changed since it was read, or can't be written.
    pub fn remove_export_rule(&self, rule: &ExportRule) -> Result<()> {
        let path = self.writable_attributes(&rule.file)?;
        // Kept as bytes: a line that isn't UTF-8 is written back as it was.
        let bytes = read_bytes_or_empty(&path)?;
        let changed = || {
            Error::Refused(format!(
                "{} changed since it was read. The list is up to date now: try again.",
                rule.file
            ))
        };
        // Each line with its ending, so the file keeps its own.
        let mut lines: Vec<&[u8]> = bytes.split_inclusive(|&b| b == b'\n').collect();
        let ix = rule.line.checked_sub(1).ok_or_else(changed)?;
        let whole = *lines.get(ix).ok_or_else(changed)?;
        let end = whole
            .iter()
            .rposition(|b| !matches!(b, b'\n' | b'\r'))
            .map_or(0, |last| last + 1);
        let body = &whole[..end];
        let ending = &whole[body.len()..];
        let bom = if ix == 0 && body.starts_with("\u{feff}".as_bytes()) {
            '\u{feff}'.len_utf8()
        } else {
            0
        };
        // The pattern as the list read it.
        let shown = String::from_utf8_lossy(&body[bom..]);
        if parse_line(&shown).ok_or_else(changed)?.pattern != rule.pattern {
            return Err(changed());
        }
        // The same line with every byte in its own place, so the spans
        // are places in the file's bytes.
        let placed = byte_for_byte(&body[bom..]);
        let parsed = parse_line(&placed).ok_or_else(changed)?;
        let Some((_, span)) = parsed
            .attributes
            .iter()
            .find(|(attribute, _)| *attribute == rule.kind.attribute())
        else {
            return Err(changed());
        };
        let next;
        if parsed.attributes.len() == 1 {
            lines.remove(ix);
        } else {
            // Just the attribute, and the space before it.
            let (start, end) = (span.start + bom, span.end + bom);
            let kept = body[..start]
                .iter()
                .rposition(|b| !matches!(b, b' ' | b'\t'))
                .map_or(0, |last| last + 1);
            next = [&body[..kept], &body[end..], ending].concat();
            lines[ix] = &next;
        }
        let out: Vec<u8> = lines.concat();
        if String::from_utf8_lossy(&out).trim().is_empty() && !self.is_tracked(&rule.file)? {
            // Bonsai's own file, now empty: gone, as before.
            return std::fs::remove_file(&path).map_err(|source| Error::Io { path, source });
        }
        write_whole(&path, &out)
    }

    fn is_tracked(&self, file: &str) -> Result<bool> {
        let git = self.git();
        let listed = git.run_unchecked(
            &git.command(["ls-files", "--error-unmatch", "--", file])
                .cwd(self.root()),
        )?;
        Ok(listed.status.success())
    }
}

fn read_or_empty(path: &Path) -> Result<String> {
    Ok(String::from_utf8_lossy(&read_bytes_or_empty(path)?).into_owned())
}

fn read_bytes_or_empty(path: &Path) -> Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// `line` as text of the same length: each byte that isn't UTF-8 becomes
/// a letter, so a place in the text is the same place in `line`.
fn byte_for_byte(line: &[u8]) -> String {
    let mut text = String::with_capacity(line.len());
    for chunk in line.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(std::iter::repeat_n('x', chunk.invalid().len()));
    }
    text
}

/// Writes `text` to `path` whole or not at all, keeping its permissions.
fn write_whole(path: &Path, text: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let next = path.with_file_name(".gitattributes.bonsai-new");
    // A link planted under that name goes first, so its target is never
    // written; then only a new file will do.
    let _ = std::fs::remove_file(&next);
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&next)
        .and_then(|mut file| file.write_all(text))
        .and_then(|()| match std::fs::metadata(path) {
            Ok(meta) => std::fs::set_permissions(&next, meta.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|()| std::fs::rename(&next, path));
    result.map_err(|source| {
        let _ = std::fs::remove_file(&next);
        Error::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_patterns_and_quotes() {
        let line = parse_line("/tests export-ignore").unwrap();
        assert_eq!(line.pattern, "/tests");
        assert_eq!(line.attributes, vec![("export-ignore", 7..20)]);
        let line = parse_line("\"my docs\" export-ignore -diff").unwrap();
        assert_eq!(line.pattern, "my docs");
        assert_eq!(
            line.attributes.iter().map(|(a, _)| *a).collect::<Vec<_>>(),
            vec!["export-ignore", "-diff"]
        );
        let line = parse_line(r#""a\"b\\c\tz" export-ignore"#).unwrap();
        assert_eq!(line.pattern, "a\"b\\c\tz");
        assert_eq!(parse_line("# note"), None);
        // Git reads a quote it can't close as part of the pattern.
        assert_eq!(
            parse_line("\"open export-ignore").unwrap().pattern,
            "\"open"
        );
        assert_eq!(parse_line(r#""a\qb" x"#).unwrap().pattern, r#""a\qb""#);
        // Quoting round-trips.
        for pattern in ["my docs", "a\"b", "c\\d", "tab\there"] {
            let written = format!("{} export-ignore", attribute_pattern(pattern));
            assert_eq!(parse_line(&written).unwrap().pattern, pattern);
        }
        assert_eq!(literal_pattern("docs/[v1] *.txt"), "/docs/\\[v1] \\*.txt");
        assert!(refuse_pattern("!x").is_some());
        assert!(refuse_pattern("./x").is_some());
        assert_eq!(refuse_pattern("docs"), None);
    }
}
