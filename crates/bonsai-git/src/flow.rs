//! Git Flow: feature, release and hotfix branches that start from and
//! finish into a development branch and a production branch (CONTEXT.md:
//! Git Flow).
//!
//! Bonsai runs it with plain Git, so the `git-flow` extension needn't be
//! installed, and reads and writes the same `gitflow.*` settings, so either
//! can carry on what the other started.

use crate::{Error, Integration, Repository, Result};

/// Which kind of Git Flow branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlowKind {
    Feature,
    Release,
    Hotfix,
}

impl FlowKind {
    pub const ALL: [Self; 3] = [Self::Feature, Self::Release, Self::Hotfix];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Feature => "Feature",
            Self::Release => "Release",
            Self::Hotfix => "Hotfix",
        }
    }

    /// Releases and hotfixes are named after a version, and tagged with it.
    #[must_use]
    pub fn is_versioned(self) -> bool {
        self != Self::Feature
    }
}

/// The repository's Git Flow settings (`gitflow.*` in its config).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowConfig {
    /// The production branch, such as `main`.
    pub main: String,
    /// The development branch, such as `develop`.
    pub develop: String,
    pub feature_prefix: String,
    pub release_prefix: String,
    pub hotfix_prefix: String,
    /// Starts each release's and hotfix's tag, such as `v`.
    pub tag_prefix: String,
}

impl FlowConfig {
    /// The usual settings, with `main` as the production branch.
    #[must_use]
    pub fn with_main(main: &str) -> Self {
        Self {
            main: main.to_owned(),
            develop: "develop".to_owned(),
            feature_prefix: "feature/".to_owned(),
            release_prefix: "release/".to_owned(),
            hotfix_prefix: "hotfix/".to_owned(),
            tag_prefix: String::new(),
        }
    }

    #[must_use]
    pub fn prefix(&self, kind: FlowKind) -> &str {
        match kind {
            FlowKind::Feature => &self.feature_prefix,
            FlowKind::Release => &self.release_prefix,
            FlowKind::Hotfix => &self.hotfix_prefix,
        }
    }

    /// Where a branch of `kind` starts: hotfixes from production, the
    /// rest from development.
    #[must_use]
    pub fn base(&self, kind: FlowKind) -> &str {
        match kind {
            FlowKind::Hotfix => &self.main,
            FlowKind::Feature | FlowKind::Release => &self.develop,
        }
    }

    /// The branches a finished branch of `kind` merges into, in order.
    #[must_use]
    pub fn targets(&self, kind: FlowKind) -> Vec<&str> {
        match kind {
            FlowKind::Feature => vec![&self.develop],
            FlowKind::Release | FlowKind::Hotfix => vec![&self.main, &self.develop],
        }
    }

    /// The Git Flow branch `branch` is, if it is one.
    #[must_use]
    pub fn branch(&self, branch: &str) -> Option<FlowBranch> {
        FlowKind::ALL.into_iter().find_map(|kind| {
            let prefix = self.prefix(kind);
            let name = branch.strip_prefix(prefix)?;
            (!prefix.is_empty() && !name.is_empty()).then(|| FlowBranch {
                kind,
                name: name.to_owned(),
            })
        })
    }

    fn entries(&self) -> [(&'static str, &str); 6] {
        [
            ("gitflow.branch.master", &self.main),
            ("gitflow.branch.develop", &self.develop),
            ("gitflow.prefix.feature", &self.feature_prefix),
            ("gitflow.prefix.release", &self.release_prefix),
            ("gitflow.prefix.hotfix", &self.hotfix_prefix),
            ("gitflow.prefix.versiontag", &self.tag_prefix),
        ]
    }
}

/// A feature, release or hotfix branch, by its name without the prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowBranch {
    pub kind: FlowKind,
    pub name: String,
}

impl FlowBranch {
    #[must_use]
    pub fn full_name(&self, config: &FlowConfig) -> String {
        format!("{}{}", config.prefix(self.kind), self.name)
    }

    /// The tag a finished release or hotfix gets.
    #[must_use]
    pub fn tag(&self, config: &FlowConfig) -> Option<String> {
        self.kind
            .is_versioned()
            .then(|| format!("{}{}", config.tag_prefix, self.name))
    }
}

/// Reads `gitflow.*` from `git config -z --get-regexp` output; `None` until
/// both branches are set.
fn parse_config(bytes: &[u8]) -> Option<FlowConfig> {
    let text = String::from_utf8_lossy(bytes);
    let mut config = FlowConfig::with_main("");
    let (mut main, mut develop) = (false, false);
    for entry in text.split('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let value = value.to_owned();
        match key {
            "gitflow.branch.master" | "gitflow.branch.main" => {
                config.main = value;
                main = true;
            }
            "gitflow.branch.develop" => {
                config.develop = value;
                develop = true;
            }
            "gitflow.prefix.feature" => config.feature_prefix = value,
            "gitflow.prefix.release" => config.release_prefix = value,
            "gitflow.prefix.hotfix" => config.hotfix_prefix = value,
            "gitflow.prefix.versiontag" => config.tag_prefix = value,
            _ => {}
        }
    }
    (main && develop && !config.main.is_empty() && !config.develop.is_empty()).then_some(config)
}

impl Repository {
    fn flow_git<I, S>(&self, args: I) -> Result<crate::Output>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.git().run(&self.git().command(args).cwd(self.root()))
    }

    fn flow_succeeds(&self, args: &[&str]) -> bool {
        self.git()
            .run_unchecked(&self.git().command(args.iter().copied()).cwd(self.root()))
            .is_ok_and(|output| output.status.success())
    }

    fn has_branch(&self, name: &str) -> bool {
        self.flow_succeeds(&["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")])
    }

    /// The repository's Git Flow settings, once it is set up.
    pub fn flow_config(&self) -> Result<Option<FlowConfig>> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["config", "-z", "--get-regexp", r"^gitflow\."])
                .cwd(self.root()),
        )?;
        Ok(parse_config(&output.stdout))
    }

    /// Settings to offer when the repository has none: `main` or `master`,
    /// whichever exists, as the production branch.
    #[must_use]
    pub fn flow_defaults(&self) -> FlowConfig {
        let main = ["main", "master"]
            .into_iter()
            .find(|name| self.has_branch(name))
            .unwrap_or("main");
        FlowConfig::with_main(main)
    }

    /// Saves `config` and creates the development branch from production
    /// when it doesn't exist yet.
    pub fn set_up_flow(&self, config: &FlowConfig) -> Result<()> {
        if !self.has_branch(&config.main) {
            return Err(Error::Refused(format!(
                "There's no branch named {}. Choose the branch your releases come from.",
                config.main
            )));
        }
        if config.main == config.develop {
            return Err(Error::Refused(
                "Development and production need branches of their own.".to_owned(),
            ));
        }
        for (key, value) in config.entries() {
            self.flow_git(["config", key, value])?;
        }
        if !self.has_branch(&config.develop) {
            self.create_branch(&config.develop, Some(&config.main), false)?;
        }
        Ok(())
    }

    /// Starts a feature, release or hotfix branch from its base and
    /// switches to it.
    pub fn flow_start(&self, config: &FlowConfig, kind: FlowKind, name: &str) -> Result<()> {
        let branch = FlowBranch {
            kind,
            name: name.trim().to_owned(),
        };
        if kind.is_versioned()
            && let Some(tag) = branch.tag(config)
            && self.flow_succeeds(&["rev-parse", "--verify", "-q", &format!("refs/tags/{tag}")])
        {
            return Err(Error::Refused(format!("Tag {tag} already exists.")));
        }
        self.create_branch(&branch.full_name(config), Some(config.base(kind)), true)
    }

    /// Finishes a feature, release or hotfix: merges it into each target
    /// (`--no-ff`, so the branch stays visible in history), tags a release
    /// or hotfix on production, then deletes it and switches to the
    /// development branch.
    ///
    /// A merge that stops with conflicts returns
    /// [`Integration::Conflicts`]. Once they're resolved and committed,
    /// finishing again skips the targets that already have the branch.
    pub fn flow_finish(&self, config: &FlowConfig, branch: &FlowBranch) -> Result<Integration> {
        let full = branch.full_name(config);
        if !self.has_branch(&full) {
            return Err(Error::Refused(format!("There's no branch named {full}.")));
        }
        for target in config.targets(branch.kind) {
            if !self.flow_succeeds(&["merge-base", "--is-ancestor", &full, target]) {
                self.checkout_branch(target)?;
                let message = format!("Merge branch '{full}' into {target}");
                let merged = self.integrate(
                    ["merge", "--no-ff", "-m", &message, &full]
                        .into_iter()
                        .map(Into::into)
                        .collect(),
                )?;
                if merged == Integration::Conflicts {
                    return Ok(Integration::Conflicts);
                }
            }
            if target == config.main
                && let Some(tag) = branch.tag(config)
                && !self.flow_succeeds(&[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/tags/{tag}"),
                ])
            {
                let message = format!("{} {}", branch.kind.label(), branch.name);
                self.create_tag(&tag, Some(&config.main), Some(&message))?;
            }
        }
        self.checkout_branch(&config.develop)?;
        self.delete_branch(&full, false)?;
        Ok(Integration::Completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings_once_both_branches_are_set() {
        assert_eq!(parse_config(b""), None);
        assert_eq!(parse_config(b"gitflow.branch.master\nmain\0"), None);
        let config = parse_config(
            b"gitflow.branch.master\nmain\0gitflow.branch.develop\ndev\0gitflow.prefix.feature\nfeat/\0gitflow.prefix.versiontag\nv\0",
        )
        .unwrap();
        assert_eq!(config.develop, "dev");
        assert_eq!(config.feature_prefix, "feat/");
        assert_eq!(config.release_prefix, "release/");
        assert_eq!(config.tag_prefix, "v");
    }

    #[test]
    fn names_branches_by_their_prefix() {
        let config = FlowConfig::with_main("main");
        assert_eq!(
            config.branch("feature/login"),
            Some(FlowBranch {
                kind: FlowKind::Feature,
                name: "login".to_owned()
            })
        );
        assert_eq!(
            config.branch("hotfix/1.0.1").unwrap().kind,
            FlowKind::Hotfix
        );
        assert_eq!(config.branch("feature/"), None);
        assert_eq!(config.branch("main"), None);
        assert_eq!(config.targets(FlowKind::Release), ["main", "develop"]);
        assert_eq!(config.base(FlowKind::Hotfix), "main");
        let release = config.branch("release/2.0").unwrap();
        assert_eq!(release.tag(&config).as_deref(), Some("2.0"));
        assert_eq!(config.branch("feature/x").unwrap().tag(&config), None);
    }
}
