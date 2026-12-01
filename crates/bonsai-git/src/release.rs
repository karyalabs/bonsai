//! A starting point for release notes: the commits since the previous tag.

use crate::{Repository, Result};

/// The commits a release for a tag brings, since the tag before it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseDraft {
    /// The nearest earlier tag, if there is one.
    pub previous: Option<String>,
    /// One `- Summary (abc1234)` line per non-merge commit, newest first.
    pub lines: Vec<String>,
}

impl ReleaseDraft {
    /// Markdown notes listing the commits.
    #[must_use]
    pub fn markdown(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let heading = match &self.previous {
            Some(previous) => format!("## Changes since {previous}\n\n"),
            None => "## Changes\n\n".to_owned(),
        };
        heading + &self.lines.join("\n")
    }
}

/// Commits listed at most, so a first release of a long history stays
/// readable.
const LIMIT: usize = 200;

impl Repository {
    /// The commits a release of `tag` brings since the previous tag.
    pub fn release_draft(&self, tag: &str) -> Result<ReleaseDraft> {
        let target = format!("refs/tags/{tag}^{{commit}}");
        let parent = format!("refs/tags/{tag}^{{commit}}~1");
        let previous = self.git().run_unchecked(
            &self
                .git()
                .command(["describe", "--tags", "--abbrev=0", &parent])
                .cwd(self.root()),
        )?;
        let previous = previous
            .status
            .success()
            .then(|| previous.stdout_lossy().trim().to_owned())
            .filter(|p| !p.is_empty());
        let range = match &previous {
            Some(previous) => format!("refs/tags/{previous}..{target}"),
            None => target,
        };
        let limit = format!("-n{LIMIT}");
        let output = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "--no-merges",
                    &limit,
                    "--format=- %s (%h)",
                    &range,
                    "--",
                ])
                .cwd(self.root()),
        )?;
        Ok(ReleaseDraft {
            previous,
            lines: output
                .stdout_lossy()
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }
}
