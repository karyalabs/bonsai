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

impl Repository {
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

    /// Deletes these ignored files and folders from disk. `-X` keeps Git
    /// from removing anything that is no longer ignored.
    pub fn remove_ignored(&self, paths: &[String]) -> Result<()> {
        for chunk in paths.chunks(256) {
            let mut args = vec![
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
