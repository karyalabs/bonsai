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

/// Runs a converter only on binary content: text passes through as it
/// is, so its diff can still be staged line by line. An empty file is
/// empty, and a file the converter can't read shows its checksum, so a
/// bad file never stops a diff.
macro_rules! readable_command {
    ($convert:literal) => {
        concat!(
            "sh -c 'f=\"$0\"; case \"$f\" in -*) f=\"./$f\";; esac; ",
            "[ -s \"$f\" ] || exit 0; ",
            "[ \"$(head -c 8000 \"$f\" | LC_ALL=C tr -dc \"\\000\" | wc -c)\" -eq 0 ] && exec cat \"$f\"; ",
            $convert,
            " 2>/dev/null || echo \"(Bonsai couldn’t show this file as text. Checksum: $(cksum < \"$f\"))\"'"
        )
    };
}

/// Every kind, in the order shown.
pub const READABLE_KINDS: &[ReadableKind] = &[
    ReadableKind {
        id: "plist",
        name: "Property lists",
        shows: "Binary .plist files as XML.",
        patterns: &["*.plist"],
        tool: "plutil",
        command: readable_command!("plutil -convert xml1 -o - \"$f\""),
    },
    ReadableKind {
        id: "strings",
        name: "Localized strings",
        shows: "UTF-16 and binary .strings files as text.",
        patterns: &["*.strings"],
        tool: "plutil",
        command: readable_command!(
            "{ if head -c 6 \"$f\" | grep -q bplist; then plutil -convert xml1 -o - \"$f\"; else iconv -f UTF-16 -t UTF-8 \"$f\"; fi; }"
        ),
    },
    ReadableKind {
        id: "documents",
        name: "Documents",
        shows: "The text of Word and OpenDocument files.",
        patterns: &["*.docx", "*.doc", "*.odt"],
        tool: "textutil",
        command: readable_command!("textutil -convert txt -stdout \"$f\""),
    },
    ReadableKind {
        id: "sqlite",
        name: "SQLite databases",
        shows: "The tables and rows of a database, as SQL.",
        patterns: &["*.sqlite", "*.sqlite3", "*.db3"],
        tool: "sqlite3",
        command: readable_command!(
            "sqlite3 -batch -init /dev/null -readonly \"file:$f?immutable=1\" .dump"
        ),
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
    /// Of those, files in Git LFS: a converted diff downloads them first.
    pub in_lfs: usize,
    /// Of those, files whose diff the repository's own attributes already
    /// set, such as `binary`: turning this on overrides that. Known only
    /// while it's off.
    pub set_by_repository: usize,
}

/// The `diff` and `filter` attributes of `paths`, as (name, value).
fn attributes_of(repository: &Repository, paths: &[Vec<u8>]) -> Vec<(String, String)> {
    if paths.is_empty() {
        return Vec::new();
    }
    let git = repository.git();
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path);
        input.push(0);
    }
    let Ok(output) = git.run(
        &git.command(["check-attr", "-z", "--stdin", "diff", "filter"])
            .stdin(input)
            .cwd(repository.root()),
    ) else {
        return Vec::new();
    };
    let fields: Vec<&[u8]> = output.stdout.split(|&b| b == 0).collect();
    fields
        .as_chunks::<3>()
        .0
        .iter()
        .map(|chunk| {
            (
                String::from_utf8_lossy(chunk[1]).into_owned(),
                String::from_utf8_lossy(chunk[2]).into_owned(),
            )
        })
        .collect()
}

impl Repository {
    /// The local attributes file's text; none when it doesn't exist.
    fn read_attributes(&self) -> Result<String> {
        let file = self.attributes_file()?;
        match std::fs::read_to_string(&file) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(source) => Err(Error::Io { path: file, source }),
        }
    }

    /// Whether files of `id` are shown as text here.
    #[must_use]
    pub fn readable_diff_on(&self, id: &str) -> bool {
        let git = self.git();
        git.run_unchecked(
            &git.command(["config", "--get", &format!("diff.bonsai-{id}.textconv")])
                .cwd(self.root()),
        )
        .is_ok_and(|output| output.status.success())
    }

    /// Whether the object `oid` looks binary to Git (a NUL in its first
    /// 8000 bytes); `None` when it can't be read. Objects over 16 MB count
    /// as binary without being read.
    #[must_use]
    pub fn blob_is_binary(&self, oid: &str) -> Option<bool> {
        let git = self.git().without_log();
        let size: u64 = git
            .run(&git.command(["cat-file", "-s", oid]).cwd(self.root()))
            .ok()?
            .stdout_lossy()
            .trim()
            .parse()
            .ok()?;
        if size > 16 << 20 {
            return Some(true);
        }
        let output = git
            .run(&git.command(["cat-file", "blob", oid]).cwd(self.root()))
            .ok()?;
        Some(output.stdout.iter().take(8000).any(|&b| b == 0))
    }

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
        let attributes = self.read_attributes()?;
        let mut states = Vec::new();
        for kind in READABLE_KINDS {
            let key = format!("diff.{}.textconv", driver(kind));
            let on = set
                .lines()
                .any(|line| line.split_whitespace().next() == Some(key.as_str()))
                && attributes.lines().any(|line| line == heading(kind));
            let mut args = vec!["ls-files".to_owned(), "-z".to_owned(), "--".to_owned()];
            args.extend(kind.patterns.iter().map(|p| format!(":(icase){p}")));
            let paths: Vec<Vec<u8>> = git
                .run_unchecked(&git.command(args).cwd(self.root()))
                .map_or_default(|output| {
                    output
                        .stdout
                        .split(|&b| b == 0)
                        .filter(|f| !f.is_empty())
                        .map(<[u8]>::to_vec)
                        .collect()
                });
            let attributes = attributes_of(self, &paths);
            let in_lfs = attributes
                .iter()
                .filter(|(name, value)| name == "filter" && value == "lfs")
                .count();
            let set_by_repository = if on {
                0
            } else {
                attributes
                    .iter()
                    .filter(|(name, value)| name == "diff" && value != "unspecified")
                    .count()
            };
            states.push(ReadableState {
                kind,
                on,
                available: tool_available(kind.tool),
                files: paths.len(),
                in_lfs,
                set_by_repository,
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
        let text = self.read_attributes()?;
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
            // Whole or not at all.
            let next = file.with_file_name("attributes.bonsai-new");
            std::fs::write(&next, out)
                .and_then(|()| std::fs::rename(&next, &file))
                .map_err(|source| Error::Io {
                    path: file.clone(),
                    source,
                })?;
        }
        if on {
            // Not cached: Git's cache is a notes ref, which mirrors and
            // backups would copy, converted text and all.
            self.set_local_config(&format!("diff.{driver}.textconv"), Some(kind.command))?;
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

impl Repository {
    /// Whether turning on `path`'s kind would show it as text: the
    /// repository doesn't already set its diff (such as `binary`), it
    /// isn't in Git LFS, and Git matches its name to the kind's patterns
    /// (names are case-sensitive unless `core.ignorecase` is on).
    #[must_use]
    pub fn can_show_as_text(&self, path: &Path, kind: &ReadableKind) -> bool {
        let attributes = attributes_of(self, &[crate::diff::path_bytes(path)]);
        let unset = attributes.iter().all(|(name, value)| match name.as_str() {
            "diff" => value == "unspecified",
            "filter" => value != "lfs",
            _ => true,
        });
        let name = path
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned());
        let ignore_case = {
            let git = self.git();
            git.run_unchecked(
                &git.command(["config", "--type=bool", "--get", "core.ignorecase"])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.stdout_lossy().trim() == "true")
        };
        let matches = kind.patterns.iter().any(|pattern| {
            pattern.strip_prefix('*').is_some_and(|suffix| {
                if ignore_case {
                    name.to_ascii_lowercase().ends_with(suffix)
                } else {
                    name.ends_with(suffix)
                }
            })
        });
        unset && matches
    }

    /// Whether `path` is text as stored on both sides of the change whose
    /// `index` line is `index` (`<old>..<new>`): a readable-diff converter
    /// passes such a file through unchanged, so its diff can be staged.
    /// A file with a filter, such as Git LFS, isn't: Git converts what
    /// the filter gives. With `work_tree`, a side not in the object store
    /// is read from the work tree.
    #[must_use]
    pub fn text_as_stored(&self, path: &Path, index: &str, work_tree: bool) -> bool {
        let Some((old, new)) = index.split_once("..") else {
            return false;
        };
        let filtered = attributes_of(self, &[crate::diff::path_bytes(path)])
            .iter()
            .any(|(name, value)| name == "filter" && value != "unspecified" && value != "unset");
        if filtered {
            return false;
        }
        [old, new].iter().all(|oid| {
            if oid.bytes().all(|b| b == b'0') {
                return true;
            }
            match self.blob_is_binary(oid) {
                Some(binary) => !binary,
                None if work_tree => std::fs::read(self.root().join(path))
                    .is_ok_and(|bytes| !bytes.iter().take(8000).any(|&b| b == 0)),
                None => false,
            }
        })
    }
}
