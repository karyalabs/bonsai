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

/// A `.gitattributes` line's pattern and attributes; `None` for a blank
/// line, a comment or a macro.
fn parse_line(line: &str) -> Option<(String, Vec<&str>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') || line.starts_with("[attr]") {
        return None;
    }
    let (pattern, rest) = if let Some(quoted) = line.strip_prefix('"') {
        let end = quoted.find('"')?;
        (
            quoted[..end].replace("\\\"", "\"").replace("\\\\", "\\"),
            &quoted[end + 1..],
        )
    } else {
        let end = line.find(char::is_whitespace).unwrap_or(line.len());
        (line[..end].to_owned(), &line[end..])
    };
    Some((pattern, rest.split_whitespace().collect()))
}

/// `pattern` written for a `.gitattributes` line: a folder's trailing
/// slash dropped (attributes never match one), quoted when it has spaces.
#[must_use]
pub fn attribute_pattern(pattern: &str) -> String {
    let pattern = pattern.trim();
    let pattern = pattern.strip_suffix('/').unwrap_or(pattern);
    if pattern.contains(char::is_whitespace) || pattern.contains('"') {
        format!("\"{}\"", pattern.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        pattern.to_owned()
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
        let files: Vec<String> = listed
            .stdout
            .split(|&b| b == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        let mut rules = Vec::new();
        let mut attribute_files: Vec<&String> = files
            .iter()
            .filter(|path| path.rsplit('/').next() == Some(".gitattributes"))
            .collect();
        let root_file = ".gitattributes".to_owned();
        if !attribute_files.contains(&&root_file) && self.root().join(&root_file).is_file() {
            attribute_files.insert(0, &root_file);
        }
        for file in attribute_files {
            let path = self.root().join(file);
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(Error::Io { path, source }),
            };
            for (ix, line) in text.lines().enumerate() {
                let Some((pattern, attributes)) = parse_line(line) else {
                    continue;
                };
                for kind in [ExportRuleKind::LeaveOut, ExportRuleKind::FillIn] {
                    if attributes.contains(&kind.attribute()) {
                        rules.push(ExportRule {
                            file: file.clone(),
                            line: ix + 1,
                            pattern: pattern.clone(),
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
        let mut input = String::new();
        for path in folders
            .iter()
            .copied()
            .chain(files.iter().map(String::as_str))
        {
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
        let fields: Vec<&[u8]> = checked.stdout.split(|&b| b == 0).collect();
        for chunk in fields.chunks(3) {
            if chunk.len() < 3 || chunk[2] != b"set" {
                continue;
            }
            let path = String::from_utf8_lossy(chunk[0]).into_owned();
            match chunk[1] {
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
        let grep = git.run_unchecked(
            &git.command(["grep", "--cached", "-l", "-z", "-I", "-F", "$Format:"])
                .cwd(self.root()),
        )?;
        let placeholders: Vec<String> = grep
            .stdout
            .split(|&b| b == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .filter(|path| !subst.contains(path) && !left_out_path(path))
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
        Ok(ExportRules {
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
        let pattern = attribute_pattern(pattern);
        if pattern.is_empty() || pattern == "\"\"" {
            return Err(Error::Refused("Type a file, folder or pattern.".to_owned()));
        }
        let path = self.root().join(".gitattributes");
        let mut text = read_or_empty(&path)?;
        let line = format!("{pattern} {}", kind.attribute());
        if text.lines().any(|existing| existing.trim() == line) {
            return Ok(());
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
        text.push('\n');
        write_whole(&path, &text)
    }

    /// Takes `rule` off its line: the line goes when nothing else is on
    /// it.
    ///
    /// # Errors
    /// When the file changed since it was read, or can't be written.
    pub fn remove_export_rule(&self, rule: &ExportRule) -> Result<()> {
        let path = self.root().join(&rule.file);
        let text = read_or_empty(&path)?;
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let changed = || {
            Error::Refused(format!(
                "{} changed since it was read. Look again.",
                rule.file
            ))
        };
        let ix = rule.line.checked_sub(1).ok_or_else(changed)?;
        let line = lines.get(ix).ok_or_else(changed)?;
        let Some((pattern, attributes)) = parse_line(line) else {
            return Err(changed());
        };
        if pattern != rule.pattern || !attributes.contains(&rule.kind.attribute()) {
            return Err(changed());
        }
        let rest: Vec<&str> = attributes
            .iter()
            .copied()
            .filter(|attribute| *attribute != rule.kind.attribute())
            .collect();
        if rest.is_empty() {
            lines.remove(ix);
        } else {
            lines[ix] = format!("{} {}", attribute_pattern(&pattern), rest.join(" "));
        }
        let mut out = lines.join("\n");
        if !lines.is_empty() {
            out.push('\n');
        }
        write_whole(&path, &out)
    }
}

fn read_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes `text` to `path` whole or not at all.
fn write_whole(path: &Path, text: &str) -> Result<()> {
    let next = path.with_file_name(".gitattributes.bonsai-new");
    std::fs::write(&next, text)
        .and_then(|()| std::fs::rename(&next, path))
        .map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_patterns_and_quotes() {
        assert_eq!(
            parse_line("/tests export-ignore"),
            Some(("/tests".to_owned(), vec!["export-ignore"]))
        );
        assert_eq!(
            parse_line("\"my docs\" export-ignore -diff"),
            Some(("my docs".to_owned(), vec!["export-ignore", "-diff"]))
        );
        assert_eq!(parse_line("# note"), None);
        assert_eq!(attribute_pattern("tests/"), "tests");
        assert_eq!(attribute_pattern("my docs"), "\"my docs\"");
    }
}
