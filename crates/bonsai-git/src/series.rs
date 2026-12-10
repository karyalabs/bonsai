//! Patch series for mailing lists: a version number, a cover letter, the
//! commit it applies to, and what changed since the last version
//! (`git format-patch -vN --cover-letter --base --range-diff`).
//!
//! Each saved version is remembered per branch under
//! `refs/bonsai/series/<branch>/v<N>` (and `v<N>-base`), with `/` in the
//! branch written `%2F`, so the next one knows its number and can show the
//! changes since.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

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
    /// The versions saved from that branch, oldest first.
    pub saved: Vec<PreviousSeries>,
}

impl SeriesPlan {
    /// The version a new one compares with: the latest saved below it.
    #[must_use]
    pub fn previous(&self, version: u32) -> Option<&PreviousSeries> {
        self.saved
            .iter()
            .rev()
            .find(|saved| saved.version < version)
    }

    /// The version to offer next.
    #[must_use]
    pub fn next_version(&self) -> u32 {
        self.saved.last().map_or(1, |saved| saved.version + 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousSeries {
    pub version: u32,
    pub base: String,
    pub tip: String,
}

/// Where a branch's versions are kept: one level, whatever its slashes.
fn series_dir(branch: &str) -> String {
    format!(
        "refs/bonsai/series/{}/",
        branch.replace('%', "%25").replace('/', "%2F")
    )
}

fn series_ref(branch: &str, version: u32) -> String {
    format!("{}v{version}", series_dir(branch))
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
        // Versions belong to the branch the commits are on.
        let branch = branch.filter(|branch| {
            self.git()
                .run_unchecked(
                    &self
                        .git()
                        .command([
                            "merge-base",
                            "--is-ancestor",
                            tip,
                            &format!("refs/heads/{branch}"),
                        ])
                        .cwd(self.root()),
                )
                .is_ok_and(|output| output.status.success())
        });
        let saved = match branch {
            Some(branch) => self.saved_series(branch)?,
            None => Vec::new(),
        };
        Ok(SeriesPlan {
            range,
            branch: branch.map(str::to_owned),
            saved,
        })
    }

    /// The versions saved from `branch`, oldest first, with where each
    /// started.
    fn saved_series(&self, branch: &str) -> Result<Vec<PreviousSeries>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(refname)%09%(objectname)",
                    &series_dir(branch),
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let prefix = format!("{}v", series_dir(branch));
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
        let mut saved: Vec<PreviousSeries> = tips
            .into_iter()
            .filter_map(|(version, tip)| {
                Some(PreviousSeries {
                    version,
                    base: bases.get(&version)?.clone(),
                    tip,
                })
            })
            .collect();
        saved.sort_by_key(|saved| saved.version);
        Ok(saved)
    }

    /// The refs remembering `branch`'s versions, or every branch's.
    fn series_refs(&self, branch: Option<&str>) -> Result<Vec<String>> {
        let dir = branch.map_or_else(|| "refs/bonsai/series/".to_owned(), series_dir);
        let output = self.git().run(
            &self
                .git()
                .command(["for-each-ref", "--format=%(refname)", &dir])
                .cwd(self.root()),
        )?;
        Ok(output.stdout_lossy().lines().map(str::to_owned).collect())
    }

    /// Forgets the versions saved from `branch`, or from every branch.
    pub(crate) fn forget_series(&self, branch: Option<&str>) -> Result<()> {
        let refs = self.series_refs(branch)?;
        if refs.is_empty() {
            return Ok(());
        }
        let input = refs.iter().fold(String::new(), |mut input, name| {
            let _ = writeln!(input, "delete {name}");
            input
        });
        self.git().run(
            &self
                .git()
                .command(["update-ref", "--stdin"])
                .cwd(self.root())
                .stdin(input.into_bytes()),
        )?;
        Ok(())
    }

    /// Carries the versions saved from `old` over to `new` after a rename.
    /// Pins left under `new` by a branch of that name deleted outside
    /// Bonsai give way.
    pub(crate) fn move_series(&self, old: &str, new: &str) -> Result<()> {
        let (from, to) = (series_dir(old), series_dir(new));
        if from == to {
            return Ok(());
        }
        let output = self.git().run(
            &self
                .git()
                .command(["for-each-ref", "--format=%(refname) %(objectname)", &from])
                .cwd(self.root()),
        )?;
        let moving: Vec<(String, String)> = output
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, oid)| (name.to_owned(), oid.to_owned()))
            .collect();
        if moving.is_empty() {
            return Ok(());
        }
        let mut input = String::new();
        for stale in self.series_refs(Some(new))? {
            let _ = writeln!(input, "delete {stale}");
        }
        for (name, oid) in &moving {
            let rest = &name[from.len()..];
            let _ = writeln!(input, "update {to}{rest} {oid}\ndelete {name}");
        }
        self.git().run(
            &self
                .git()
                .command(["update-ref", "--stdin"])
                .cwd(self.root())
                .stdin(input.into_bytes()),
        )?;
        Ok(())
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

        // Recipients are only the ones shown, and patches use the
        // prefixes `git am` expects whatever the diff settings.
        let mut args: Vec<std::ffi::OsString> = vec![
            "format-patch".into(),
            "--no-signature".into(),
            "--no-to".into(),
            "--no-cc".into(),
            "--src-prefix=a/".into(),
            "--dst-prefix=b/".into(),
            "--cover-from-description=none".into(),
            // Only what the sheet shows: no extra headers, attachments or
            // threading from format.* settings.
            "--no-add-header".into(),
            "--no-attach".into(),
            "--no-thread".into(),
            format!("--subject-prefix={}", options.prefix.trim()).into(),
        ];
        args.push(
            if commits.len() > 1 || options.cover.is_some() {
                "--numbered"
            } else {
                "--no-numbered"
            }
            .into(),
        );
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
        let previous = plan
            .previous(options.version)
            .filter(|_| options.since_previous && plan.range.is_some());
        if let Some(previous) = previous {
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

        // Files half finished are taken away, so the folder can be used again.
        let finish = || -> Result<()> {
            if let Some(first) = files.first()
                && (options.cover.is_some() || previous.is_some())
            {
                let io = |source| Error::Io {
                    path: first.clone(),
                    source,
                };
                let mut text = std::fs::read_to_string(first).map_err(io)?;
                if let Some(cover) = &options.cover {
                    // The blurb first: it's below the subject, so a subject
                    // that mentions it can't pull the body into the headers.
                    for (marker, value) in [
                        ("*** BLURB HERE ***", cover.body.trim_end()),
                        ("*** SUBJECT HERE ***", cover.subject.trim()),
                    ] {
                        if !text.contains(marker) {
                            return Err(Error::Refused(
                                "Git wrote the cover letter in a way Bonsai didn't expect, so Bonsai took the files away again.".to_owned(),
                            ));
                        }
                        text = text.replacen(marker, value, 1);
                    }
                }
                // Git names the version before this one; the one compared with
                // can be older.
                if let Some(previous) = previous
                    && previous.version + 1 != options.version
                {
                    text = text.replacen(
                        &format!("Range-diff against v{}:", options.version - 1),
                        &format!("Range-diff against v{}:", previous.version),
                        1,
                    );
                }
                std::fs::write(first, text).map_err(io)?;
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
            Ok(())
        };
        if let Err(error) = finish() {
            for file in &files {
                let _ = std::fs::remove_file(file);
            }
            return Err(error);
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_versions_under_the_branch() {
        assert_eq!(
            super::series_ref("topic/x%y", 2),
            "refs/bonsai/series/topic%2Fx%25y/v2"
        );
    }
}
