//! Patch series for mailing lists: a version number, a cover letter, the
//! commit it applies to, and what changed since the last version
//! (`git format-patch -vN --cover-letter --base --range-diff`).
//!
//! Each saved version is remembered per branch under
//! `refs/bonsai/series/<branch>/v<N>` (and `v<N>-base`), so the next one
//! knows its number and can show the changes since.

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

/// How to write a series.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesOptions {
    /// 1 writes no version; 2 and up give `[PATCH v2 …]`.
    pub version: u32,
    /// What goes in the brackets before the version, such as `RFC PATCH`.
    pub prefix: String,
    pub cover: Option<CoverLetter>,
    /// Name the commit the series applies to (`base-commit:`).
    pub base: bool,
    /// Show what changed since the previous version (a range-diff).
    pub since_previous: bool,
    pub to: Vec<String>,
    pub cc: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverLetter {
    pub subject: String,
    pub body: String,
}

/// What Bonsai knows about the commits before writing them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesPlan {
    /// The commits as `base..tip` when they're in a row and the oldest has
    /// a parent. Only then can the series name its base or be compared
    /// with an earlier version.
    pub range: Option<(String, String)>,
    /// The branch its versions are remembered under.
    pub branch: Option<String>,
    /// The latest version saved from that branch.
    pub previous: Option<PreviousSeries>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousSeries {
    pub version: u32,
    pub base: String,
    pub tip: String,
}

fn series_ref(branch: &str, version: u32) -> String {
    format!("refs/bonsai/series/{branch}/v{version}")
}

impl Repository {
    fn rev(&self, spec: &str) -> Option<String> {
        let output = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["rev-parse", "--verify", "--quiet", "--end-of-options", spec])
                    .cwd(self.root()),
            )
            .ok()?;
        output
            .status
            .success()
            .then(|| output.stdout_lossy().trim().to_owned())
    }

    /// Looks at `commits` (newest first, as History lists them) before
    /// saving them as a series from `branch`.
    pub fn plan_series(&self, commits: &[&str], branch: Option<&str>) -> Result<SeriesPlan> {
        self.refuse_merges_in_series(commits)?;
        let mut full = Vec::with_capacity(commits.len());
        for commit in commits {
            full.push(
                self.rev(&format!("{commit}^{{commit}}"))
                    .ok_or_else(|| Error::Refused(format!("{commit} isn't a commit.")))?,
            );
        }
        let (Some(tip), Some(oldest)) = (full.first(), full.last()) else {
            return Ok(SeriesPlan::default());
        };
        let range = self.rev(&format!("{oldest}^")).and_then(|base| {
            let listed = self
                .git()
                .run(
                    &self
                        .git()
                        .command(["rev-list", &format!("{base}..{tip}"), "--"])
                        .cwd(self.root()),
                )
                .ok()?
                .stdout_lossy();
            let mut listed: Vec<&str> = listed.lines().collect();
            let mut chosen: Vec<&str> = full.iter().map(String::as_str).collect();
            listed.sort_unstable();
            chosen.sort_unstable();
            (listed == chosen).then(|| (base, tip.clone()))
        });
        let previous = match branch {
            Some(branch) => self.previous_series(branch)?,
            None => None,
        };
        Ok(SeriesPlan {
            range,
            branch: branch.map(str::to_owned),
            previous,
        })
    }

    /// The latest version saved from `branch`, with where it started.
    fn previous_series(&self, branch: &str) -> Result<Option<PreviousSeries>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(refname)%09%(objectname)",
                    &format!("refs/bonsai/series/{branch}/"),
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let prefix = format!("refs/bonsai/series/{branch}/v");
        let mut tips = Vec::new();
        let mut bases = std::collections::HashMap::new();
        for line in text.lines() {
            let Some((name, oid)) = line.split_once('\t') else {
                continue;
            };
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            if let Some(version) = rest.strip_suffix("-base") {
                if let Ok(version) = version.parse::<u32>() {
                    bases.insert(version, oid.to_owned());
                }
            } else if let Ok(version) = rest.parse::<u32>() {
                tips.push((version, oid.to_owned()));
            }
        }
        Ok(tips
            .into_iter()
            .filter_map(|(version, tip)| {
                Some(PreviousSeries {
                    version,
                    base: bases.get(&version)?.clone(),
                    tip,
                })
            })
            .max_by_key(|previous| previous.version))
    }

    /// Writes `commits` (newest first, as History lists them) into the new
    /// or empty folder `folder` as a numbered series, and remembers the
    /// version under the plan's branch. Returns the files, cover letter
    /// first.
    pub fn save_series(
        &self,
        commits: &[&str],
        folder: &Path,
        options: &SeriesOptions,
        plan: &SeriesPlan,
    ) -> Result<Vec<PathBuf>> {
        self.refuse_merges_in_series(commits)?;
        let refuse = |why: &str| Err(Error::Refused(why.to_owned()));
        if !(1..=99).contains(&options.version) {
            return refuse("The version has to be a number from 1 to 99.");
        }
        let one_line = |text: &str| !text.contains(['\n', '\r']);
        if options.prefix.trim().is_empty()
            || !one_line(&options.prefix)
            || options.prefix.contains([']', '['])
        {
            return refuse(
                "The subject prefix can't be empty or have brackets or line breaks in it.",
            );
        }
        if !options
            .to
            .iter()
            .chain(&options.cc)
            .all(|address| one_line(address))
        {
            return refuse("Each address goes on its own, without line breaks.");
        }
        if let Some(cover) = &options.cover
            && (cover.subject.trim().is_empty() || !one_line(&cover.subject))
        {
            return refuse("The cover letter needs a one-line subject.");
        }
        let folder = &self.root().join(folder);
        self.ensure_empty_folder(folder)?;

        let mut args: Vec<std::ffi::OsString> = vec![
            "format-patch".into(),
            "--no-signature".into(),
            format!("--subject-prefix={}", options.prefix.trim()).into(),
        ];
        if commits.len() > 1 || options.cover.is_some() {
            args.push("--numbered".into());
        }
        if options.version > 1 {
            args.push(format!("--reroll-count={}", options.version).into());
        }
        args.push(
            if options.cover.is_some() {
                "--cover-letter"
            } else {
                "--no-cover-letter"
            }
            .into(),
        );
        match (&plan.range, options.base) {
            (Some((base, _)), true) => args.push(format!("--base={base}").into()),
            _ => args.push("--no-base".into()),
        }
        if options.since_previous
            && plan.range.is_some()
            && let Some(previous) = &plan.previous
        {
            if commits.len() > 1 && options.cover.is_none() {
                return refuse(
                    "The changes since the last version go in the cover letter. Add one, or leave them out.",
                );
            }
            args.push(format!("--range-diff={}..{}", previous.base, previous.tip).into());
        }
        for address in &options.to {
            args.push(format!("--to={}", address.trim()).into());
        }
        for address in &options.cc {
            args.push(format!("--cc={}", address.trim()).into());
        }
        args.push("-o".into());
        args.push(folder.as_os_str().to_owned());
        match &plan.range {
            Some((base, tip)) => args.push(format!("{base}..{tip}").into()),
            None if commits.len() == 1 => {
                args.push("-1".into());
                args.push(commits[0].into());
            }
            None => {
                // Unsorted keeps the order given, and format-patch writes
                // them in reverse of it: oldest first.
                args.push("--no-walk=unsorted".into());
                args.extend(commits.iter().map(std::ffi::OsString::from));
            }
        }
        args.push("--".into());
        let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
        let files: Vec<PathBuf> = output
            .stdout_lossy()
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| self.root().join(line))
            .collect();

        if let Some(cover) = &options.cover
            && let Some(letter) = files.first()
        {
            let io = |source| Error::Io {
                path: letter.clone(),
                source,
            };
            let text = std::fs::read_to_string(letter).map_err(io)?;
            let text = text
                .replacen("*** SUBJECT HERE ***", cover.subject.trim(), 1)
                .replacen("*** BLURB HERE ***", cover.body.trim_end(), 1);
            std::fs::write(letter, text).map_err(io)?;
        }

        if let (Some(branch), Some((base, tip))) = (&plan.branch, &plan.range) {
            let name = series_ref(branch, options.version);
            let input = format!("update {name} {tip}\nupdate {name}-base {base}\n");
            self.git().run(
                &self
                    .git()
                    .command(["update-ref", "--stdin"])
                    .cwd(self.root())
                    .stdin(input.into_bytes()),
            )?;
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_versions_under_the_branch() {
        assert_eq!(
            super::series_ref("topic/x", 2),
            "refs/bonsai/series/topic/x/v2"
        );
    }
}
