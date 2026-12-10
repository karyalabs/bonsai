//! Readable diffs for Mac files: `textconv` presets that show binary
//! property lists, `.strings` files, documents and SQLite databases as text
//! in diffs, with tools that ship with macOS. They're set up for this
//! clone only, in `.git/config` and `.git/info/attributes`, so nothing is
//! committed and teammates without the tools are unaffected.

use std::{fmt::Write as _, path::Path};

use crate::{Error, Repository, Result};

/// A kind of file Bonsai can show as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadableKind {
    /// Also the diff driver's name, after `bonsai-`.
    pub id: &'static str,
    /// Such as "Property lists".
    pub name: &'static str,
    /// What the diff shows instead.
    pub shows: &'static str,
    /// Attribute patterns, matched against file names.
    pub patterns: &'static [&'static str],
    /// The program it needs.
    pub tool: &'static str,
    /// The command Git runs with the file's path after it.
    pub command: &'static str,
}

/// Every kind, in the order shown.
pub const READABLE_KINDS: &[ReadableKind] = &[
    ReadableKind {
        id: "plist",
        name: "Property lists",
        shows: "Binary .plist files as XML.",
        patterns: &["*.plist"],
        tool: "plutil",
        command: "plutil -convert xml1 -o -",
    },
    ReadableKind {
        id: "strings",
        name: "Localized strings",
        shows: "UTF-16 and binary .strings and .stringsdict files as text.",
        patterns: &["*.strings", "*.stringsdict"],
        tool: "plutil",
        command: "plutil -p",
    },
    ReadableKind {
        id: "documents",
        name: "Documents",
        shows: "The text of Word, RTF, OpenDocument and web archive files.",
        patterns: &["*.docx", "*.doc", "*.rtf", "*.odt", "*.webarchive"],
        tool: "textutil",
        command: "textutil -convert txt -stdout",
    },
    ReadableKind {
        id: "sqlite",
        name: "SQLite databases",
        shows: "The tables and rows of a database, as SQL.",
        patterns: &["*.sqlite", "*.sqlite3", "*.db3"],
        tool: "sqlite3",
        command: "sh -c 'sqlite3 -readonly \"$0\" .dump'",
    },
];

/// The line that starts Bonsai's patterns for `kind` in the attributes.
fn heading(kind: &ReadableKind) -> String {
    format!("# Bonsai: readable diffs for {}", kind.id)
}

fn driver(kind: &ReadableKind) -> String {
    format!("bonsai-{}", kind.id)
}

/// The kind whose patterns match `path`'s file name, ignoring case.
#[must_use]
pub fn readable_kind_for(path: &Path) -> Option<&'static ReadableKind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    READABLE_KINDS.iter().find(|kind| {
        kind.patterns.iter().any(|pattern| {
            pattern
                .strip_prefix('*')
                .is_some_and(|suffix| name.ends_with(suffix))
        })
    })
}

/// Whether `tool` can be run.
#[must_use]
pub fn tool_available(tool: &str) -> bool {
    std::process::Command::new("sh")
        .args(["-c", &format!("command -v {tool}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A kind's state in a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadableState {
    pub kind: &'static ReadableKind,
    pub on: bool,
    /// Its tool is on this Mac.
    pub available: bool,
    /// Tracked files it applies to.
    pub files: usize,
}

impl Repository {
    fn attributes_file(&self) -> Result<std::path::PathBuf> {
        self.git_path("info/attributes")
    }

    /// Each kind, whether it's on here, and how many tracked files it
    /// covers.
    ///
    /// # Errors
    /// When Git can't be run.
    pub fn readable_diffs(&self) -> Result<Vec<ReadableState>> {
        let git = self.git();
        let set = git
            .run_unchecked(
                &git.command(["config", "--get-regexp", r"^diff\.bonsai-.*\.textconv$"])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        let attributes = std::fs::read_to_string(self.attributes_file()?).unwrap_or_default();
        let mut states = Vec::new();
        for kind in READABLE_KINDS {
            let key = format!("diff.{}.textconv", driver(kind));
            let on = set
                .lines()
                .any(|line| line.split_whitespace().next() == Some(key.as_str()))
                && attributes.lines().any(|line| line == heading(kind));
            let mut args = vec!["ls-files".to_owned(), "-z".to_owned(), "--".to_owned()];
            args.extend(kind.patterns.iter().map(|p| format!(":(icase){p}")));
            let files = git
                .run_unchecked(&git.command(args).cwd(self.root()))
                .map_or(0, |output| {
                    output
                        .stdout
                        .split(|&b| b == 0)
                        .filter(|f| !f.is_empty())
                        .count()
                });
            states.push(ReadableState {
                kind,
                on,
                available: tool_available(kind.tool),
                files,
            });
        }
        Ok(states)
    }

    /// Turns showing `id`'s files as text on or off for this clone.
    ///
    /// # Errors
    /// When `id` isn't a kind, or the config or attributes can't be
    /// written.
    pub fn set_readable_diff(&self, id: &str, on: bool) -> Result<()> {
        let kind = READABLE_KINDS
            .iter()
            .find(|kind| kind.id == id)
            .ok_or_else(|| Error::Refused(format!("No readable diff called {id}.")))?;
        let driver = driver(kind);
        let file = self.attributes_file()?;
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        // Bonsai's block: its heading and the patterns after it.
        let mut kept: Vec<&str> = Vec::new();
        let mut skipping = false;
        for line in text.lines() {
            if line == heading(kind) {
                skipping = true;
                continue;
            }
            if skipping
                && kind
                    .patterns
                    .iter()
                    .any(|p| line == format!("{p} diff={driver}"))
            {
                continue;
            }
            skipping = false;
            kept.push(line);
        }
        let mut out = kept.join("\n");
        if on {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&heading(kind));
            for pattern in kind.patterns {
                let _ = write!(out, "\n{pattern} diff={driver}");
            }
        }
        if !out.is_empty() {
            out.push('\n');
        }
        if out != text {
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            std::fs::write(&file, out).map_err(|source| Error::Io {
                path: file.clone(),
                source,
            })?;
        }
        if on {
            self.set_local_config(&format!("diff.{driver}.textconv"), Some(kind.command))?;
            self.set_local_config(&format!("diff.{driver}.cachetextconv"), Some("true"))?;
        } else {
            let git = self.git();
            // Gone already is fine.
            let _ = git.run_unchecked(
                &git.command([
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--remove-section".to_owned(),
                    format!("diff.{driver}"),
                ])
                .cwd(self.root()),
            )?;
            // Its cached conversions.
            let _ = git.run_unchecked(
                &git.command([
                    "update-ref".to_owned(),
                    "-d".to_owned(),
                    format!("refs/notes/textconv/{driver}"),
                ])
                .cwd(self.root()),
            )?;
        }
        Ok(())
    }
}
