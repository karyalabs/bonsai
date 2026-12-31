//! Settings that apply to one repository: its committer identity, commit
//! signing, fetch pruning, remembered conflict resolutions and hooks (CONTEXT.md: Repository settings).
//!
//! Each value is written to the repository's own config, overriding the
//! global one; clearing it falls back to the global value again.

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

/// One config value: what this repository sets, and what it would inherit
/// from the global or system config without it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigValue {
    pub local: Option<String>,
    pub inherited: Option<String>,
}

impl ConfigValue {
    /// The value Git uses.
    #[must_use]
    pub fn effective(&self) -> Option<&str> {
        self.local.as_deref().or(self.inherited.as_deref())
    }
}

/// How commits made in this repository are signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningChoice {
    /// Whatever the global config says.
    Inherit,
    Off,
    OpenPgp,
    Ssh,
}

/// A script Git runs at a point such as before a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hook {
    /// Such as `pre-commit`.
    pub name: String,
    pub path: PathBuf,
    /// Executable, so Git runs it.
    pub enabled: bool,
}

/// This repository's settings, as read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoSettings {
    pub name: ConfigValue,
    pub email: ConfigValue,
    /// `commit.gpgsign`.
    pub sign: ConfigValue,
    /// `gpg.format`: `openpgp`, `ssh` or `x509`.
    pub format: ConfigValue,
    /// `user.signingkey`.
    pub key: ConfigValue,
    /// `fetch.prune`.
    pub prune: ConfigValue,
    /// `rerere.enabled`: Git records how conflicts were resolved and
    /// resolves the same conflict that way next time.
    pub rerere: ConfigValue,
    /// `rebase.updateRefs`: rebasing a branch also moves the branches
    /// stacked inside it, whose tips are among its commits.
    pub update_refs: ConfigValue,
    /// `merge.conflictStyle`: `merge` marks only the two sides of a
    /// conflict; `diff3` and `zdiff3` also show the original lines.
    pub conflict_style: ConfigValue,
    /// `core.fsmonitor`: a background process watches the working tree so
    /// status doesn't have to look at every file.
    pub fsmonitor: ConfigValue,
    /// Whether the repository is in the global `maintenance.repo` list, so
    /// Git's scheduled maintenance keeps it fast.
    pub maintained: bool,
    /// Where Git looks for hooks.
    pub hooks_dir: PathBuf,
    /// Hooks live outside this repository's Git folder (`core.hooksPath`):
    /// shared with other repositories, or tracked files here, so Bonsai
    /// doesn't turn them on or off.
    pub hooks_shared: bool,
    pub hooks: Vec<Hook>,
}

impl RepoSettings {
    /// The signing choice this repository makes for itself.
    #[must_use]
    pub fn signing(&self) -> SigningChoice {
        match self.sign.local.as_deref().map(is_true) {
            None => SigningChoice::Inherit,
            Some(false) => SigningChoice::Off,
            Some(true) => match self.format.effective() {
                Some("ssh") => SigningChoice::Ssh,
                _ => SigningChoice::OpenPgp,
            },
        }
    }

    /// Whether commits are signed without this repository's own choice.
    #[must_use]
    pub fn inherits_signing(&self) -> bool {
        self.sign.inherited.as_deref().is_some_and(is_true)
    }

    /// Whether this repository's own conflict style shows the original
    /// lines; `None` when it leaves the style to the global config.
    #[must_use]
    pub fn shows_base(&self) -> Option<bool> {
        self.conflict_style.local.as_deref().map(shows_base)
    }

    /// Whether conflicts show the original lines, whoever set the style.
    #[must_use]
    pub fn effectively_shows_base(&self) -> bool {
        self.conflict_style.effective().is_some_and(shows_base)
    }
}

/// Changes to make; `None` fields clear the repository's own value, so the
/// global one applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoSettingsEdit {
    pub name: Option<String>,
    pub email: Option<String>,
    pub signing: SigningChoice,
    pub key: Option<String>,
    pub prune: Option<bool>,
    pub rerere: Option<bool>,
    pub update_refs: Option<bool>,
    pub fsmonitor: Option<bool>,
    /// Conflicts show the lines as they were before either side changed
    /// them (`zdiff3`, or `diff3` on older Git), or only the two sides.
    pub show_base: Option<bool>,
}

/// Git reads the style case-sensitively and refuses any other spelling.
fn shows_base(style: &str) -> bool {
    matches!(style, "diff3" | "zdiff3")
}

/// The first Git with `zdiff3`, which leaves lines both sides changed the
/// same way out of the marked region; older Git gets `diff3`. An older Git
/// sharing the repository (such as in a container) refuses `zdiff3`.
const ZDIFF3_SINCE: crate::GitVersion = crate::GitVersion::new(2, 35, 0);

fn is_true(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "1"
    )
}

/// Hooks Git knows, so stray files in the folder aren't listed.
const HOOKS: [&str; 20] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
];

/// Reads `git config --show-scope --list` output into a value for `key`.
fn config_value(list: &str, key: &str) -> ConfigValue {
    let mut value = ConfigValue::default();
    for line in list.lines() {
        let Some((scope, entry)) = line.split_once('\t') else {
            continue;
        };
        let Some((name, text)) = entry.split_once('=') else {
            continue;
        };
        if !name.eq_ignore_ascii_case(key) {
            continue;
        }
        // Later entries win, as in Git.
        if scope == "local" || scope == "worktree" {
            value.local = Some(text.to_owned());
        } else {
            value.inherited = Some(text.to_owned());
        }
    }
    value
}

impl Repository {
    fn config_git<I, S>(&self, args: I) -> Result<crate::Output>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.git()
            .run_unchecked(&self.git().command(args).cwd(self.root()))
    }

    /// [`Self::config_git`], kept out of the activity log: settings can
    /// hold passwords and tokens.
    fn private_config_git<I, S>(&self, args: I) -> Result<crate::Output>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.git()
            .run_unchecked(&self.git().command(args).cwd(self.root()).private())
    }

    /// Reads this repository's settings and the hooks it has.
    pub fn repo_settings(&self) -> Result<RepoSettings> {
        let list = self
            .private_config_git(["config", "--show-scope", "--list"])?
            .stdout_lossy();
        let hooks_dir = self.hooks_dir()?;
        Ok(RepoSettings {
            name: config_value(&list, "user.name"),
            email: config_value(&list, "user.email"),
            sign: config_value(&list, "commit.gpgsign"),
            format: config_value(&list, "gpg.format"),
            key: config_value(&list, "user.signingkey"),
            prune: config_value(&list, "fetch.prune"),
            rerere: config_value(&list, "rerere.enabled"),
            update_refs: config_value(&list, "rebase.updateRefs"),
            fsmonitor: config_value(&list, "core.fsmonitor"),
            conflict_style: config_value(&list, "merge.conflictStyle"),
            maintained: self.is_maintained(),
            hooks: list_hooks(&hooks_dir),
            hooks_shared: self.hooks_shared(&hooks_dir),
            hooks_dir,
        })
    }

    /// Writes `edit` to this repository's config. Only a choice that differs
    /// from what the config says now is written: a value set by hand that
    /// the choices can't tell apart (such as `x509` signing, or a monitor
    /// hook) stays as it is, and so do the settings that go with it.
    pub fn apply_repo_settings(&self, edit: &RepoSettingsEdit) -> Result<()> {
        let clean = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let now = self.repo_settings()?;
        for (key, value, now) in [
            ("user.name", &edit.name, &now.name),
            ("user.email", &edit.email, &now.email),
            ("user.signingkey", &edit.key, &now.key),
        ] {
            let value = clean(value);
            if value != clean(&now.local) {
                self.set_local_config(key, value.as_deref())?;
            }
        }
        if edit.signing != now.signing() {
            let (sign, format) = match edit.signing {
                SigningChoice::Inherit => (None, None),
                SigningChoice::Off => (Some("false"), None),
                SigningChoice::OpenPgp => (Some("true"), Some("openpgp")),
                SigningChoice::Ssh => (Some("true"), Some("ssh")),
            };
            self.set_local_config("commit.gpgsign", sign)?;
            // Annotated tags follow commits, so a release tag is signed too.
            self.set_local_config("tag.gpgSign", sign)?;
            self.set_local_config("gpg.format", format)?;
        }
        let text = |on: Option<bool>| on.map(|on| if on { "true" } else { "false" });
        let changed =
            |choice: Option<bool>, now: &ConfigValue| choice != now.local.as_deref().map(is_true);
        // What goes with a choice only when it's on.
        let only_on = |on: Option<bool>| on.filter(|on| *on).map(|_| "true");
        if changed(edit.prune, &now.prune) {
            self.set_local_config("fetch.prune", text(edit.prune))?;
        }
        if changed(edit.rerere, &now.rerere) {
            self.set_local_config("rerere.enabled", text(edit.rerere))?;
            // A remembered resolution is also staged, so the file leaves the
            // conflicted list instead of waiting to be marked resolved.
            self.set_local_config("rerere.autoUpdate", only_on(edit.rerere))?;
        }
        if changed(edit.update_refs, &now.update_refs) {
            self.set_local_config("rebase.updateRefs", text(edit.update_refs))?;
        }
        if changed(edit.fsmonitor, &now.fsmonitor) {
            self.set_local_config("core.fsmonitor", text(edit.fsmonitor))?;
            // The untracked cache goes with the monitor: together they let
            // status skip unchanged folders too.
            self.set_local_config("core.untrackedCache", only_on(edit.fsmonitor))?;
        }
        // Leave a style the user set alone unless the choice changed: a
        // hand-set diff3 stays diff3, and an odd value isn't replaced.
        let current = self
            .config_git(["config", "--local", "--get", "merge.conflictStyle"])?
            .stdout_lossy();
        let current = Some(current.trim()).filter(|v| !v.is_empty());
        if edit.show_base != current.map(shows_base) {
            let style = edit.show_base.map(|on| {
                if !on {
                    "merge"
                } else if self.git().version() >= ZDIFF3_SINCE {
                    "zdiff3"
                } else {
                    "diff3"
                }
            });
            self.set_local_config("merge.conflictStyle", style)?;
        }
        Ok(())
    }

    /// Whether Git's scheduled maintenance includes this repository.
    #[must_use]
    pub fn is_maintained(&self) -> bool {
        let Ok(output) = self.config_git(["config", "--global", "--get-all", "maintenance.repo"])
        else {
            return false;
        };
        let root = std::fs::canonicalize(self.root()).unwrap_or_else(|_| self.root().to_owned());
        output.stdout_lossy().lines().any(|line| {
            let path = std::path::Path::new(line.trim());
            path == root || std::fs::canonicalize(path).is_ok_and(|p| p == root)
        })
    }

    /// Adds this repository to Git's scheduled maintenance, or takes it
    /// out. Adding also starts the schedule (hourly prefetch and commit
    /// graph, daily loose objects, weekly repack) when `schedule` is set;
    /// taking one out leaves the schedule running for the others.
    pub fn set_background_maintenance(&self, on: bool, schedule: bool) -> Result<()> {
        let args: &[&str] = match (on, schedule) {
            (true, true) => &["maintenance", "start"],
            (true, false) => &["maintenance", "register"],
            // Git 2.41 and later refuse to take out a repository that
            // isn't in; older ones have no --force to say that's fine.
            (false, _) if !self.is_maintained() => return Ok(()),
            (false, _) => &["maintenance", "unregister"],
        };
        self.git()
            .run(&self.git().command(args.iter().copied()).cwd(self.root()))?;
        Ok(())
    }

    /// Sets `key` in this repository's config, or removes it.
    pub fn set_local_config(&self, key: &str, value: Option<&str>) -> Result<()> {
        let output = match value {
            Some(value) => self.config_git(["config", "--local", key, value])?,
            None => self.config_git(["config", "--local", "--unset-all", key])?,
        };
        // 5: there was nothing to unset.
        match output.status.code() {
            Some(0) => Ok(()),
            Some(5) if value.is_none() => Ok(()),
            _ => Err(Error::Refused(format!(
                "Git couldn't set {key}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }

    /// The folder Git runs hooks from, honouring `core.hooksPath`.
    pub fn hooks_dir(&self) -> Result<PathBuf> {
        let output = self.config_git(["rev-parse", "--git-path", "hooks"])?;
        let path = PathBuf::from(output.stdout_lossy().trim());
        Ok(if path.is_absolute() {
            path
        } else {
            self.root().join(path)
        })
    }

    /// Whether `hooks_dir` is outside this repository's Git folder, where
    /// changing a hook would reach other repositories or show up as a
    /// change to commit.
    /// Also true for a hook file that is a link to somewhere else, and
    /// when Git can't say where its folder is.
    fn hooks_shared(&self, hooks_dir: &Path) -> bool {
        let common =
            match self.config_git(["rev-parse", "--path-format=absolute", "--git-common-dir"]) {
                Ok(output) if output.status.success() => {
                    PathBuf::from(output.stdout_lossy().trim())
                }
                _ => return true,
            };
        if common.as_os_str().is_empty() {
            return true;
        }
        let canonical =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        !canonical(hooks_dir).starts_with(canonical(&common))
    }

    /// Turns a hook on or off by making it executable or not; its script
    /// stays where it is. Refused for hooks outside this repository's Git
    /// folder: see [`RepoSettings::hooks_shared`].
    pub fn set_hook_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        if !HOOKS.contains(&name) {
            return Err(Error::Refused(format!("{name} isn't a Git hook.")));
        }
        let dir = self.hooks_dir()?;
        // The file itself too: a hook can be a link to a tracked script.
        if self.hooks_shared(&dir) || self.hooks_shared(&dir.join(name)) {
            return Err(Error::Refused(format!(
                "This hook is kept outside this repository's Git folder, in {}, where other repositories or this one's own files share it. Change it there.",
                dir.display()
            )));
        }
        let path = dir.join(name);
        set_executable(&path, enabled).map_err(|source| Error::Io { path, source })
    }
}

fn list_hooks(dir: &Path) -> Vec<Hook> {
    let mut hooks: Vec<Hook> = HOOKS
        .iter()
        .filter_map(|name| {
            let path = dir.join(name);
            let metadata = std::fs::metadata(&path)
                .ok()
                .filter(std::fs::Metadata::is_file)?;
            Some(Hook {
                name: (*name).to_owned(),
                enabled: is_executable(&metadata),
                path,
            })
        })
        .collect();
    hooks.sort_by(|a, b| a.name.cmp(&b.name));
    hooks
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn set_executable(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)?.permissions();
    let mode = permissions.mode();
    permissions.set_mode(if executable {
        mode | ((mode & 0o444) >> 2)
    } else {
        mode & !0o111
    });
    std::fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn set_executable(_: &Path, _: bool) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "Hooks are turned on and off by their executable bit.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_values_override_inherited_ones() {
        let list = "system\tuser.name=Root\nglobal\tuser.name=Ada Lovelace\nlocal\tuser.name=Ada\nglobal\tcommit.gpgsign=true\n";
        let name = config_value(list, "user.name");
        assert_eq!(name.local.as_deref(), Some("Ada"));
        assert_eq!(name.inherited.as_deref(), Some("Ada Lovelace"));
        assert_eq!(name.effective(), Some("Ada"));
        let settings = RepoSettings {
            sign: config_value(list, "commit.gpgsign"),
            ..RepoSettings::default()
        };
        assert_eq!(settings.signing(), SigningChoice::Inherit);
        assert!(settings.inherits_signing());
    }
}
