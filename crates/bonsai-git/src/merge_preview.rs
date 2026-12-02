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
}

impl Repository {
    /// Works out what merging `head` into `base` would meet, with
    /// `git merge-tree`, which writes no files and moves no branch.
    ///
    /// # Errors
    /// When either revision is missing or Git can't merge their histories.
    pub fn merge_preview(&self, base: &str, head: &str) -> Result<MergePreview> {
        let git = self.git();
        let merge = git.run_unchecked(
            &git.command([
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                base,
                head,
            ])
            .cwd(self.root()),
        )?;
        // 0 is a clean merge and 1 one with conflicts; anything else is a
        // failure, such as a missing revision.
        let conflicts = match merge.status.code() {
            Some(0) => Vec::new(),
            Some(1) => parse_conflicted(&merge.stdout_lossy()),
            _ => {
                return Err(Error::Failed {
                    record: Box::new(merge.record),
                });
            }
        };
        let count = git.run(
            &git.command(["rev-list", "--count", &format!("{head}..{base}")])
                .cwd(self.root()),
        )?;
        let behind = count.stdout_lossy().trim().parse().unwrap_or(0);
        Ok(MergePreview { conflicts, behind })
    }
}

/// The conflicted files `merge-tree --name-only` lists after the tree it
/// wrote, each once.
fn parse_conflicted(stdout: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for line in stdout.lines().skip(1) {
        if line.is_empty() {
            break;
        }
        if !files.iter().any(|f| f == line) {
            files.push(line.to_owned());
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::parse_conflicted;

    #[test]
    fn lists_each_conflicted_file_once() {
        let out =
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904\nsrc/a.rs\nsrc/a.rs\nREADME.md\n\nignored\n";
        assert_eq!(parse_conflicted(out), ["src/a.rs", "README.md"]);
    }
}
