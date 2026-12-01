//! What the Insights view charts: who committed on the current branch and
//! when, and which files change most. Dates are on the local calendar, so a
//! commit made at 23:30 lands on the day it was made here.

use std::{collections::HashMap, path::PathBuf};

use crate::{Repository, Result};

/// Commits whose changed files the churn list reads at most.
pub const CHURN_LIMIT: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InsightsCommit {
    /// Local calendar day, in days since 1970-01-01.
    pub day: i32,
    /// 0 is Monday.
    pub weekday: u8,
    /// Local hour, 0 to 23.
    pub hour: u8,
    /// Index into [`Insights::authors`].
    pub author: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InsightsAuthor {
    pub name: String,
    pub email: String,
}

/// The files one commit changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChurnCommit {
    pub day: i32,
    /// Indexes into [`Insights::paths`].
    pub paths: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Insights {
    /// Today on the local calendar, in days since 1970-01-01.
    pub today: i32,
    pub authors: Vec<InsightsAuthor>,
    /// Non-merge commits on HEAD, newest first.
    pub commits: Vec<InsightsCommit>,
    pub paths: Vec<PathBuf>,
    /// The newest [`CHURN_LIMIT`] non-merge commits' changed files.
    pub churn: Vec<ChurnCommit>,
    /// Whether HEAD has more commits than the churn list read.
    pub churn_truncated: bool,
}

/// Days since 1970-01-01 for a date on the proleptic Gregorian calendar.
/// Months and days are small, so the casts are exact.
#[must_use]
#[allow(clippy::cast_possible_wrap)]
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i32 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month as i32;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day as i32 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The calendar date of a day since 1970-01-01: (year, month, day).
#[must_use]
#[allow(clippy::cast_sign_loss)]
pub fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i32::from(month <= 2);
    (year, month, day)
}

/// Reads `YYYY-MM-DD` as days since 1970-01-01.
fn parse_day(text: &str) -> Option<i32> {
    let mut parts = text.splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    ((1..=12).contains(&month) && (1..=31).contains(&day))
        .then(|| days_from_civil(year, month, day))
}

/// Parses `git log -z --format=%ad%x1f%aN%x1f%aE` with
/// `--date=format-local:%Y-%m-%d %u %H`.
#[must_use]
pub fn parse_commits(text: &str) -> (Vec<InsightsAuthor>, Vec<InsightsCommit>) {
    let mut authors = Vec::new();
    let mut index: HashMap<String, u32> = HashMap::new();
    let mut commits = Vec::new();
    for record in text.split('\0') {
        let record = record.trim_matches('\n');
        let mut fields = record.splitn(3, '\x1f');
        let (Some(date), Some(name), Some(email)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let mut date = date.split(' ');
        let (Some(day), Some(weekday), Some(hour)) = (
            date.next().and_then(parse_day),
            date.next().and_then(|w| w.parse::<u8>().ok()),
            date.next().and_then(|h| h.parse::<u8>().ok()),
        ) else {
            continue;
        };
        // One person, one row, whatever case their email was typed in.
        let key = if name.trim().is_empty() {
            email.to_ascii_lowercase()
        } else {
            name.trim().to_owned()
        };
        let author = *index.entry(key).or_insert_with(|| {
            authors.push(InsightsAuthor {
                name: name.trim().to_owned(),
                email: email.trim().to_owned(),
            });
            u32::try_from(authors.len() - 1).unwrap_or(u32::MAX)
        });
        commits.push(InsightsCommit {
            day,
            weekday: weekday.clamp(1, 7) - 1,
            hour: hour.min(23),
            author,
        });
    }
    (authors, commits)
}

/// Parses `git log --format=%x01%ad --name-only` with
/// `--date=format-local:%Y-%m-%d`.
#[must_use]
pub fn parse_churn(text: &str) -> (Vec<PathBuf>, Vec<ChurnCommit>) {
    let mut paths = Vec::new();
    let mut index: HashMap<&str, u32> = HashMap::new();
    let mut commits = Vec::new();
    for record in text.split('\x01') {
        let mut lines = record.lines();
        let Some(day) = lines.next().and_then(|d| parse_day(d.trim())) else {
            continue;
        };
        let changed = lines
            .filter(|line| !line.is_empty())
            .map(|line| {
                *index.entry(line).or_insert_with(|| {
                    paths.push(PathBuf::from(line));
                    u32::try_from(paths.len() - 1).unwrap_or(u32::MAX)
                })
            })
            .collect();
        commits.push(ChurnCommit {
            day,
            paths: changed,
        });
    }
    (paths, commits)
}

/// Days since 1970-01-01 for a `git var GIT_COMMITTER_IDENT` line, which
/// ends in the current Unix time and the local UTC offset.
fn today_from_ident(ident: &str) -> Option<i32> {
    let mut fields = ident.split_whitespace().rev();
    let offset = fields.next()?;
    let time: i64 = fields.next()?.parse().ok()?;
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let digits = offset.trim_start_matches(['+', '-']);
    let hours: i64 = digits.get(0..2)?.parse().ok()?;
    let minutes: i64 = digits.get(2..4)?.parse().ok()?;
    let local = time + sign * (hours * 3600 + minutes * 60);
    i32::try_from(local.div_euclid(86_400)).ok()
}

impl Repository {
    /// Reads who committed on HEAD and when, and which files the newest
    /// commits changed. An unborn HEAD has no insights.
    pub fn insights(&self) -> Result<Insights> {
        let today = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["var", "GIT_COMMITTER_IDENT"])
                    .cwd(self.root())
                    .env("GIT_COMMITTER_NAME", "Bonsai")
                    .env("GIT_COMMITTER_EMAIL", "bonsai@localhost"),
            )
            .ok()
            .and_then(|output| today_from_ident(output.stdout_lossy().trim()))
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| i32::try_from(d.as_secs() / 86_400).unwrap_or(0))
            });
        if self.head_is_unborn()? {
            return Ok(Insights {
                today,
                ..Insights::default()
            });
        }
        let output = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "-z",
                    "--no-merges",
                    "--date=format-local:%Y-%m-%d %u %H",
                    "--format=%ad%x1f%aN%x1f%aE",
                    "HEAD",
                    "--",
                ])
                .cwd(self.root()),
        )?;
        let (authors, commits) = parse_commits(&output.stdout_lossy());
        let limit = format!("-n{CHURN_LIMIT}");
        let output = self.git().run(
            &self
                .git()
                .command([
                    "-c",
                    "core.quotePath=false",
                    "log",
                    "--no-merges",
                    "--no-renames",
                    &limit,
                    "--date=format-local:%Y-%m-%d",
                    "--format=%x01%ad",
                    "--name-only",
                    "HEAD",
                    "--",
                ])
                .cwd(self.root()),
        )?;
        let (paths, churn) = parse_churn(&output.stdout_lossy());
        Ok(Insights {
            today,
            churn_truncated: commits.len() > churn.len(),
            authors,
            commits,
            paths,
            churn,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_dates_both_ways() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(civil_from_days(days_from_civil(2026, 12, 1)), (2026, 12, 1));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn parses_commits_and_merges_authors_by_name() {
        let text = "2026-11-30 1 09\x1fAda\x1fada@example.com\0\n2026-11-29 7 23\x1fAda\x1fADA@work.com\0\n2026-11-28 6 14\x1fGrace\x1fgrace@example.com\0";
        let (authors, commits) = parse_commits(text);
        assert_eq!(authors.len(), 2);
        assert_eq!(commits.len(), 3);
        assert_eq!(commits[0].author, commits[1].author);
        assert_eq!(commits[0].weekday, 0);
        assert_eq!(commits[1].weekday, 6);
        assert_eq!(commits[1].hour, 23);
        assert_eq!(commits[2].day, days_from_civil(2026, 11, 28));
    }

    #[test]
    fn parses_churn() {
        let text = "\x012026-11-30\n\na.rs\nsrc/b c.rs\n\x012026-11-29\n\na.rs\n";
        let (paths, commits) = parse_churn(text);
        assert_eq!(paths, [PathBuf::from("a.rs"), PathBuf::from("src/b c.rs")]);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].paths, [0, 1]);
        assert_eq!(commits[1].paths, [0]);
    }

    #[test]
    fn reads_today_from_the_committer_ident() {
        // 2026-12-01 23:30 UTC is already 2 December at +0100.
        let time = i64::from(days_from_civil(2026, 12, 1)) * 86_400 + 23 * 3600 + 1800;
        let today = today_from_ident(&format!("Ada <a@b> {time} +0100")).unwrap();
        assert_eq!(civil_from_days(today), (2026, 12, 2));
        let today = today_from_ident(&format!("Ada <a@b> {time} -0500")).unwrap();
        assert_eq!(civil_from_days(today), (2026, 12, 1));
    }
}
