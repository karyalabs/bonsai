//! Whether a branch would merge cleanly into another, worked out without
//! touching the working tree: what a pull request's merge would meet.

use crate::{Error, Repository, Result};

/// How merging `head` into `base` would go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergePreview {
    /// Files both sides changed in ways Git can't combine, empty when the
    /// merge is clean.
    pub conflicts: Vec<String>,
    /// Commits on `base` that `head` doesn't have yet.
    pub behind: u32,
    /// Commits on `head` that `base` doesn't have yet: none means `head`
    /// is already merged.
    pub ahead: u32,
}

impl Repository {
    /// Works out what merging `head` into `base` would meet, with
    /// `git merge-tree` (Git 2.38 or later), which moves no branch and
    /// touches no file; it only adds objects. In a partial clone it fetches
    /// nothing, and fails instead where it would need to.
    ///
    /// # Errors
    /// When Git can't tell, such as for a missing revision, one that isn't
    /// a commit, unrelated histories, or an older Git.
    pub fn merge_preview(&self, base: &str, head: &str) -> Result<MergePreview> {
        let git = self.git();
        let (base, head) = (format!("{base}^{{commit}}"), format!("{head}^{{commit}}"));
        let merge = git.run_unchecked(
            &git.command([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
                &base,
                &head,
            ])
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root()),
        )?;
        // 0 is a clean merge and 1 one with conflicts, after the tree it
        // wrote; anything else, or a 1 without that, is a failure.
        let fields: Vec<&[u8]> = merge.stdout.split(|&b| b == 0).collect();
        let wrote_tree = fields
            .first()
            .is_some_and(|tree| tree.len() >= 40 && tree.iter().all(u8::is_ascii_hexdigit));
        let conflicts = match merge.status.code() {
            Some(0) if wrote_tree => Vec::new(),
            Some(1) if wrote_tree => {
                let mut files: Vec<String> = Vec::new();
                for file in fields[1..].iter().take_while(|f| !f.is_empty()) {
                    let file = String::from_utf8_lossy(file).into_owned();
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
                if files.is_empty() {
                    return Err(Error::Failed {
                        record: Box::new(merge.record),
                    });
                }
                files
            }
            _ => {
                return Err(Error::Failed {
                    record: Box::new(merge.record),
                });
            }
        };
        let count = git.run(
            &git.command([
                "rev-list",
                "--left-right",
                "--count",
                &format!("{base}...{head}"),
            ])
            .cwd(self.root()),
        )?;
        let counts = count.stdout_lossy();
        let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
        let behind = counts.next().unwrap_or(0);
        let ahead = counts.next().unwrap_or(0);
        Ok(MergePreview {
            conflicts,
            behind,
            ahead,
        })
    }
}
