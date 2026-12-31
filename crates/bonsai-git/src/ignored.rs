//! Ignored files: what `.gitignore` keeps out of Git (build output, caches,
//! dependencies, local settings), measured and removed on request
//! (CONTEXT.md: Ignored files).

use std::path::Path;

use crate::{Repository, Result};

/// One ignored file, or a folder whose contents are all ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredEntry {
    /// Relative to the root; a folder ends with `/`.
    pub path: String,
    pub is_dir: bool,
    /// Bytes on disk, counting every file inside a folder.
    pub bytes: u64,
}

/// The rule that ignores a path, as `git check-ignore -v` finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreSource {
    /// The file the rule is in, as Git names it: relative to the root for
    /// a `.gitignore` or `info/exclude`, absolute for a global file.
    pub file: String,
    pub line: usize,
    pub pattern: String,
}

impl IgnoreSource {
    /// Where the rule is, in words: whose file and which line.
    #[must_use]
    pub fn describe(&self) -> String {
        let pattern = &self.pattern;
        let file = &self.file;
        let line = self.line;
        if file.ends_with("info/exclude") {
            format!("Ignored just for you ({pattern}, in info/exclude)")
        } else if file == ".gitignore"
            || file.ends_with("/.gitignore") && !Path::new(file).is_absolute()
        {
            format!("Ignored by {file}, line {line} ({pattern})")
        } else {
            // core.excludesFile, named as configured.
            format!("Ignored by your global ignore file {file}, line {line} ({pattern})")
        }
    }
}

impl Repository {
    /// The rule that ignores each of `paths`, if one does; `None` for a
    /// path Git doesn't ignore.
    pub fn ignore_sources(&self, paths: &[String]) -> Result<Vec<Option<IgnoreSource>>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        // Exits 1 when nothing is ignored; --non-matching lists every path,
        // and --no-index finds rules for tracked ones too.
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "check-ignore",
                    "-v",
                    "-z",
                    "--non-matching",
                    "--no-index",
                    "--stdin",
                ])
                .cwd(self.root())
                .stdin(input),
        )?;
        let text = output.stdout_lossy();
        let mut found = std::collections::HashMap::new();
        let mut fields = text.split('\0');
        while let (Some(file), Some(line), Some(pattern), Some(path)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        {
            // A matching `!rule` is what un-ignores the path.
            if file.is_empty() || pattern.starts_with('!') {
                continue;
            }
            found.insert(
                path.to_owned(),
                IgnoreSource {
                    file: file.to_owned(),
                    line: line.parse().unwrap_or_default(),
                    pattern: pattern.to_owned(),
                },
            );
        }
        Ok(paths.iter().map(|path| found.remove(path)).collect())
    }

    /// The ignored files and folders in the working tree, largest first.
    /// A folder that holds only ignored files is one entry.
    pub fn ignored_entries(&self) -> Result<Vec<IgnoredEntry>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--ignored=traditional",
                    "--untracked-files=normal",
                ])
                .cwd(self.root()),
        )?;
        let root = self.root();
        let mut entries: Vec<IgnoredEntry> = parse_ignored(&output.stdout_lossy())
            .into_iter()
            .map(|path| {
                let is_dir = path.ends_with('/');
                let bytes = disk_size(&root.join(path.trim_end_matches('/')));
                IgnoredEntry {
                    path,
                    is_dir,
                    bytes,
                }
            })
            .collect();
        entries.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        Ok(entries)
    }

    /// Tracked files that the ignore rules match: added before the rule
    /// was, or forced in with `add -f`. Git keeps tracking them, so
    /// ignoring them does nothing until they stop being tracked.
    pub fn tracked_ignored(&self) -> Result<Vec<String>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "ls-files",
                    "-z",
                    "--stage",
                    "-t",
                    "--cached",
                    "--ignored",
                    "--exclude-standard",
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let mut paths: Vec<String> = text
            .split('\0')
            // "<tag> <mode> <oid> <stage>\t<path>"
            .filter_map(|record| {
                let (info, path) = record.split_once('\t')?;
                let mut fields = info.split(' ');
                let tag = fields.next()?;
                let mode = fields.next()?;
                // Not a submodule (untracking one leaves .gitmodules
                // behind), nor outside a sparse checkout (newer Git's `rm`
                // leaves those alone), nor conflicted (untracking would
                // settle the conflict as a deletion).
                (mode != "160000" && tag != "S" && tag != "M").then(|| path.to_owned())
            })
            .collect();
        paths.dedup();
        Ok(paths)
    }

    /// Deletes these ignored files and folders from disk. `-X` keeps Git
    /// from removing anything that is no longer ignored. The paths are
    /// names as they are, not patterns.
    pub fn remove_ignored(&self, paths: &[String]) -> Result<()> {
        for chunk in paths.chunks(256) {
            let mut args = vec![
                "--literal-pathspecs".to_owned(),
                "clean".to_owned(),
                "-f".to_owned(),
                "-d".to_owned(),
                "-X".to_owned(),
                "-q".to_owned(),
                "--".to_owned(),
            ];
            args.extend(chunk.iter().cloned());
            self.git().run(&self.git().command(args).cwd(self.root()))?;
        }
        Ok(())
    }
}

/// The ignored (`!!`) paths in `git status --porcelain=v1 -z
/// --ignored=traditional` output, where a folder holding only ignored files
/// is one entry ending in `/`.
#[must_use]
pub fn parse_ignored(text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut fields = text.split('\0');
    while let Some(field) = fields.next() {
        if let Some(path) = field.strip_prefix("!! ") {
            paths.push(path.to_owned());
        } else if field.starts_with(['R', 'C']) {
            // A rename or copy is followed by its original path.
            fields.next();
        }
    }
    paths
}

/// The bytes in a file, or in every file under a folder. Symbolic links
/// count as themselves and aren't followed.
fn disk_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}
