//! Commit trailers (`Reviewed-by: …`, `Fixes: …`) this repository's
//! history uses, so the composer can offer them.

use std::collections::HashMap;

use crate::{Repository, Result};

/// A trailer key the history uses, with its values, most used first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrailerKind {
    /// As most commits spell it, such as `Reviewed-by`.
    pub key: String,
    /// How many of the commits read use it.
    pub count: usize,
    /// Its values, most recent first, each once.
    pub values: Vec<String>,
}

/// Keys the composer offers its own way.
const OWN_MENU: [&str; 2] = ["co-authored-by", "signed-off-by"];

/// How many commits are read.
const COMMITS_READ: &str = "--max-count=1000";

/// Values kept per key.
pub const TRAILER_VALUES: usize = 4;

/// Keys kept.
pub const TRAILER_KINDS: usize = 8;

const RECORD: char = '\u{1e}';

impl Repository {
    /// The trailer keys recent commits on any branch use, most used first,
    /// leaving out `Co-authored-by` and `Signed-off-by`, which the composer
    /// has its own ways to add.
    ///
    /// # Errors
    /// When Git can't read the history. An unborn branch has none.
    pub fn recent_trailers(&self) -> Result<Vec<TrailerKind>> {
        if self.head_is_unborn()? {
            return Ok(Vec::new());
        }
        let git = self.git();
        let output = git.run(
            &git.command([
                "log",
                "--exclude=refs/bonsai/*",
                "--all",
                COMMITS_READ,
                "--no-show-signature",
                "--encoding=UTF-8",
                "--format=%x1e%(trailers:only,unfold)",
            ])
            .cwd(self.root()),
        )?;
        Ok(kinds_from_log(&output.stdout_lossy()))
    }
}

/// A key's tally: lower-cased key, spellings with their counts, how many
/// commits use it, and its values.
type Tally = (String, HashMap<String, usize>, usize, Vec<String>);

/// Reads `log --format=%x1e%(trailers:only,unfold)` output, newest first.
fn kinds_from_log(log: &str) -> Vec<TrailerKind> {
    // By lower-cased key: spellings with their counts, and values.
    let mut kinds: Vec<Tally> = Vec::new();
    for commit in log.split(RECORD) {
        let mut seen_here: Vec<String> = Vec::new();
        for line in commit.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            let lower = key.to_lowercase();
            // Git older than the format's options prints it as is.
            if key.is_empty()
                || key.starts_with('%')
                || value.is_empty()
                || key.contains(char::is_whitespace)
                || OWN_MENU.contains(&lower.as_str())
            {
                continue;
            }
            let index = kinds
                .iter()
                .position(|kind| kind.0 == lower)
                .unwrap_or_else(|| {
                    kinds.push((lower.clone(), HashMap::new(), 0, Vec::new()));
                    kinds.len() - 1
                });
            let kind = &mut kinds[index];
            *kind.1.entry(key.to_owned()).or_default() += 1;
            if !seen_here.contains(&lower) {
                kind.2 += 1;
                seen_here.push(lower);
            }
            if kind.3.len() < TRAILER_VALUES && !kind.3.iter().any(|v| v == value) {
                kind.3.push(value.to_owned());
            }
        }
    }
    let mut kinds: Vec<TrailerKind> = kinds
        .into_iter()
        .map(|(lower, spellings, count, values)| TrailerKind {
            key: spellings
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map_or(lower, |(spelling, _)| spelling),
            count,
            values,
        })
        .collect();
    // Most used first; a stable sort keeps the newest first among equals.
    kinds.sort_by_key(|kind| std::cmp::Reverse(kind.count));
    kinds.truncate(TRAILER_KINDS);
    kinds
}

#[cfg(test)]
mod tests {
    use super::kinds_from_log;

    #[test]
    fn counts_keys_once_per_commit_and_keeps_recent_values() {
        let log = "\u{1e}Reviewed-by: Grace <g@x>\nFixes: #12\n\n\u{1e}\n\u{1e}reviewed-by: Ada <a@x>\nReviewed-by: Grace <g@x>\nCo-authored-by: Alan <al@x>\n\n\u{1e}Reviewed-by: Ada <a@x>\nNot a trailer line\n";
        let kinds = kinds_from_log(log);
        assert_eq!(kinds.len(), 2);
        assert_eq!(kinds[0].key, "Reviewed-by");
        assert_eq!(kinds[0].count, 3);
        assert_eq!(kinds[0].values, ["Grace <g@x>", "Ada <a@x>"]);
        assert_eq!(kinds[1].key, "Fixes");
        assert_eq!(kinds[1].values, ["#12"]);
    }
}
