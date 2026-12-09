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
        let base: &[&str] = if tracked { &["HEAD"] } else { &["--cached"] };
        let mut names = vec![
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=ACMR",
            "--no-renames",
        ];
        names.extend(base);
        let listed = self
            .git()
            .run(&self.git().command(names).cwd(self.root()))?;
        let paths: Vec<String> = listed
            .stdout_lossy()
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        let mut warnings = self.conflict_markers(base)?;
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
        let mut patch = vec![
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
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
        let diff = self
            .git()
            .run(&self.git().command(patch).cwd(self.root()))?;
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
        Ok(warnings)
    }
}

impl Repository {
    /// Conflict markers that committing would add, from `git diff --check`,
    /// one warning per file.
    fn conflict_markers(&self, base: &[&str]) -> Result<Vec<CommitWarning>> {
        let git = self.git();
        let mut args = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--check",
            "--no-color",
            "--no-ext-diff",
            "--submodule=short",
        ];
        args.extend(base);
        // Exit code 2 is how --check says it found something.
        let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
        Ok(parse_conflict_markers(&output.stdout_lossy()))
    }
}

/// The `leftover conflict marker` lines of `git diff --check` output, one
/// warning per file with its first marker's line and how many it has.
fn parse_conflict_markers(output: &str) -> Vec<CommitWarning> {
    let mut warnings: Vec<CommitWarning> = Vec::new();
    for line in output.lines() {
        // The offending lines themselves follow each report, after a sign.
        if line.starts_with(['+', '-', ' ']) {
            continue;
        }
        let Some(place) = line.strip_suffix(": leftover conflict marker") else {
            continue;
        };
        let Some((path, number)) = place.rsplit_once(':') else {
            continue;
        };
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        match warnings.iter_mut().find(|w| w.path() == path) {
            Some(CommitWarning::ConflictMarkers { count, .. }) => *count += 1,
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
        let output = "src/a.rs:3: leftover conflict marker\nsrc/a.rs:5: leftover conflict marker\nnotes.md:9: trailing whitespace.\n+hello \nb:c.txt:1: leftover conflict marker\n";
        assert_eq!(
            parse_conflict_markers(output),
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
