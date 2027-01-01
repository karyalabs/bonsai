//! Commit guard: what a commit is about to add that it probably shouldn't,
//! checked before committing (CONTEXT.md: Commit guard).

use crate::patch::header_path;
use crate::{Repository, Result, credentials_in, sensitive_name};

/// Files at or over this size get a warning: GitHub warns at 50 MB and
/// refuses files over 100 MB.
pub const LARGE_FILE: u64 = 50 * 1024 * 1024;

/// How much of the added text is searched for credentials.
const SCAN_LIMIT: usize = 8 * 1024 * 1024;

/// One reason to look again before committing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitWarning {
    /// A file whose name usually holds secrets, such as `.env`.
    SensitiveFile { path: String },
    /// Added lines that look like a credential, such as an AWS key.
    Credential { path: String, kind: &'static str },
    /// A file big enough that hosts warn about or refuse it.
    LargeFile { path: String, bytes: u64 },
    /// Conflict markers left in a file, from the first one's line on.
    ConflictMarkers {
        path: String,
        line: u32,
        count: usize,
    },
}

impl CommitWarning {
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::SensitiveFile { path }
            | Self::Credential { path, .. }
            | Self::LargeFile { path, .. }
            | Self::ConflictMarkers { path, .. } => path,
        }
    }
}

impl Repository {
    /// What committing would add that looks like a secret or is very large:
    /// the staged changes, or every tracked change when `tracked` (Commit
    /// stages them first).
    pub fn commit_warnings(&self, tracked: bool) -> Result<Vec<CommitWarning>> {
        // Before the first commit there's no HEAD to compare with: the empty
        // tree (whichever hash this repository uses) stands in for it.
        let git = self.git();
        let head = if git
            .run(
                &git.command(["rev-parse", "--verify", "-q", "HEAD"])
                    .cwd(self.root()),
            )
            .is_ok()
        {
            "HEAD".to_owned()
        } else {
            git.run(
                &git.command(["hash-object", "-t", "tree", "--stdin"])
                    .stdin(Vec::new())
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned()
        };
        let tracked_base = [head.as_str()];
        let base: &[&str] = if tracked {
            &tracked_base
        } else {
            &["--cached"]
        };
        let mut names = vec![
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=ACMR",
            "--no-renames",
        ];
        names.extend(base);
        let mut patch = vec![
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            // What gets committed, not a text converter's view of it.
            "--no-textconv",
            "--no-renames",
            "--diff-filter=ACMR",
            // A submodule as its commit, not the diff of its files that
            // `diff.submodule=diff` asks for, whose paths aren't this
            // repository's.
            "--submodule=short",
            // `added_lines` strips `b/`, whatever `diff.noprefix` says.
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        patch.extend(base);
        // Three diffs of the same changes that only read: run at once, as
        // the commit waits for them.
        let (listed, marked, diff) = std::thread::scope(|scope| {
            let marked = scope.spawn(|| self.diff_check(base));
            let diff = scope.spawn(|| git.run(&git.command(patch).cwd(self.root())));
            (
                git.run(&git.command(names).cwd(self.root())),
                marked.join().expect("marker thread"),
                diff.join().expect("diff thread"),
            )
        });
        let listed = listed?;
        let paths: Vec<String> = listed
            .stdout_lossy()
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        let mut warnings = Vec::new();
        for path in &paths {
            if sensitive_name(path.as_bytes()) {
                warnings.push(CommitWarning::SensitiveFile { path: path.clone() });
            }
            let bytes = std::fs::metadata(self.root().join(path)).map_or(0, |m| m.len());
            if bytes >= LARGE_FILE {
                warnings.push(CommitWarning::LargeFile {
                    path: path.clone(),
                    bytes,
                });
            }
        }
        if paths.is_empty() {
            return Ok(warnings);
        }
        let markers = parse_conflict_markers(&marked?, &paths);
        let diff = diff?;
        for (path, added) in added_lines(&diff.stdout_lossy()) {
            // A file already flagged by name needs no second warning.
            if warnings
                .iter()
                .any(|w| matches!(w, CommitWarning::SensitiveFile { path: p } if *p == path))
            {
                continue;
            }
            for kind in credentials_in(added.as_bytes()) {
                warnings.push(CommitWarning::Credential {
                    path: path.clone(),
                    kind,
                });
            }
        }
        // Last, so a long list of them doesn't push secrets out of view.
        warnings.extend(markers);
        Ok(warnings)
    }
}

impl Repository {
    /// The output of `git diff --check`, which lists conflict markers.
    fn diff_check(&self, base: &[&str]) -> Result<String> {
        let git = self.git();
        let mut args = vec![
            "diff",
            "--check",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
        ];
        args.extend(base);
        let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
        // 2 is how --check says it found something; anything else but 0
        // is a failure, not a clean bill.
        match output.status.code() {
            Some(0 | 2) => Ok(output.stdout_lossy()),
            _ => Err(crate::Error::Refused(format!(
                "Git couldn't check for conflict markers: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }
}

/// The `leftover conflict marker` reports of `git diff --check` output for
/// `paths`, one warning per file with its first marker's line and how many
/// it has. Git prints paths unquoted, so a report counts only when its path
/// is one of `paths`, which also skips the echoed lines of other reports.
fn parse_conflict_markers(output: &str, paths: &[String]) -> Vec<CommitWarning> {
    let mut warnings: Vec<CommitWarning> = Vec::new();
    for line in output.lines() {
        let Some(place) = line.strip_suffix(": leftover conflict marker") else {
            continue;
        };
        let Some((path, number)) = place.rsplit_once(':') else {
            continue;
        };
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        if !paths.iter().any(|known| known == path) {
            continue;
        }
        match warnings.last_mut() {
            Some(CommitWarning::ConflictMarkers {
                path: last, count, ..
            }) if last == path => {
                *count += 1;
            }
            _ => warnings.push(CommitWarning::ConflictMarkers {
                path: path.to_owned(),
                line: number,
                count: 1,
            }),
        }
    }
    warnings
}

/// The added lines of each file in a `-U0` patch, up to [`SCAN_LIMIT`]
/// bytes in all.
#[must_use]
pub fn added_lines(diff: &str) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = Vec::new();
    let mut total = 0;
    let mut previous = "";
    for line in diff.lines() {
        let header = previous.starts_with("--- ");
        previous = line;
        if header && line.starts_with("+++ ") {
            if let Some(path) = header_path(line, "+++ ", "b/") {
                files.push((path, String::new()));
            }
        } else if let Some(added) = line.strip_prefix('+')
            && let Some((_, text)) = files.last_mut()
            && total < SCAN_LIMIT
        {
            total += added.len() + 1;
            text.push_str(added);
            text.push('\n');
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_conflict_markers_from_diff_check() {
        let output = "src/a.rs:3: leftover conflict marker\nsrc/a.rs:5: leftover conflict marker\nnotes.md:9: trailing whitespace.\n+hello \nb:c.txt:1: leftover conflict marker\n+x:1: leftover conflict marker\n";
        let paths = ["src/a.rs", "notes.md", "b:c.txt"].map(str::to_owned);
        assert_eq!(
            parse_conflict_markers(output, &paths),
            [
                CommitWarning::ConflictMarkers {
                    path: "src/a.rs".into(),
                    line: 3,
                    count: 2
                },
                CommitWarning::ConflictMarkers {
                    path: "b:c.txt".into(),
                    line: 1,
                    count: 1
                },
            ]
        );
    }
}
