//! Every Git setting in effect for a repository, with where it comes from,
//! and edits to the exact file a setting lives in.

use std::path::PathBuf;

use crate::{Error, Repository, Result};

/// Which layer of Git's configuration a setting comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ConfigScope {
    System,
    Global,
    Local,
    Worktree,
    /// `-c` or `GIT_CONFIG_*` in the environment Bonsai runs Git with.
    Command,
    Other,
}

impl ConfigScope {
    fn parse(text: &str) -> Self {
        match text {
            "system" => Self::System,
            "global" => Self::Global,
            "local" => Self::Local,
            "worktree" => Self::Worktree,
            "command" => Self::Command,
            _ => Self::Other,
        }
    }
}

/// One setting line, in the order Git reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigEntry {
    pub scope: ConfigScope,
    /// The file it's written in; `None` for the command line, a blob or
    /// standard input.
    pub file: Option<PathBuf>,
    /// As Git prints it: section and name lower case, any subsection as
    /// written.
    pub key: String,
    /// `None` for a bare `name` line, which Git reads as true.
    pub value: Option<String>,
    /// A later line sets the same key. For most keys Git uses only the last
    /// value; some (such as `remote.*.fetch`) are lists.
    pub set_again: bool,
}

impl ConfigEntry {
    /// The value as shown, with credentials in URLs and headers hidden.
    #[must_use]
    pub fn shown_value(&self) -> String {
        let Some(value) = &self.value else {
            return "true".to_owned();
        };
        let key = self.key.as_str();
        let name = key.rsplit('.').next().unwrap_or(key);
        if name == "extraheader" {
            // `Authorization: Bearer xyz` keeps only the header's name.
            return match value.split_once(':') {
                Some((header, _)) => format!("{header}: ***"),
                None => "***".to_owned(),
            };
        }
        if name.contains("password") || name.contains("token") || name.contains("secret") {
            return "***".to_owned();
        }
        crate::redact::redact(value)
    }

    /// Whether Git runs this setting's value as a program or shell command.
    #[must_use]
    pub fn runs_program(&self) -> bool {
        let key = self.key.as_str();
        let (section, rest) = key.split_once('.').unwrap_or((key, ""));
        let name = rest.rsplit('.').next().unwrap_or(rest);
        let value = self.value.as_deref().unwrap_or("");
        match section {
            "alias" => value.trim_start().starts_with('!'),
            "core" => {
                matches!(
                    name,
                    "sshcommand" | "pager" | "editor" | "askpass" | "hookspath"
                ) || (name == "fsmonitor"
                    && !matches!(
                        value.to_ascii_lowercase().as_str(),
                        "" | "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0"
                    ))
            }
            "credential" => name == "helper",
            "diff" => matches!(name, "textconv" | "command"),
            "difftool" | "mergetool" => matches!(name, "cmd" | "path"),
            "filter" => matches!(name, "clean" | "smudge" | "process"),
            "merge" => name == "driver",
            "gpg" => name == "program",
            "sequence" => name == "editor",
            "pager" | "browser" => true,
            "uploadpack" => name == "packobjectshook",
            "web" => name == "browser",
            _ => false,
        }
    }

    /// Whether Bonsai can change or remove this line: it's in a file, and
    /// a bare `name` line is the only line for its key there.
    #[must_use]
    pub fn editable(&self, all: &[ConfigEntry]) -> bool {
        self.file.is_some()
            && (self.value.is_some()
                || all
                    .iter()
                    .filter(|other| other.file == self.file && other.key == self.key)
                    .count()
                    == 1)
    }
}

/// Where a new setting goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewSettingScope {
    /// This repository's `.git/config`.
    Local,
    /// The user's own settings for every repository.
    Global,
}

/// Parses `git config --list --show-origin --show-scope -z`.
fn parse_entries(output: &[u8], root: &std::path::Path) -> Vec<ConfigEntry> {
    let mut fields = output.split(|&b| b == 0);
    let mut entries = Vec::new();
    while let (Some(scope), Some(origin), Some(pair)) =
        (fields.next(), fields.next(), fields.next())
    {
        if scope.is_empty() && origin.is_empty() {
            break;
        }
        let origin = String::from_utf8_lossy(origin);
        let file = origin.strip_prefix("file:").map(|path| {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        });
        let pair = String::from_utf8_lossy(pair);
        let (key, value) = match pair.split_once('\n') {
            Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
            None => (pair.into_owned(), None),
        };
        entries.push(ConfigEntry {
            scope: ConfigScope::parse(&String::from_utf8_lossy(scope)),
            file,
            key,
            value,
            set_again: false,
        });
    }
    let mut seen = std::collections::HashSet::new();
    for entry in entries.iter_mut().rev() {
        entry.set_again = !seen.insert(entry.key.clone());
    }
    entries
}

/// Checks a key the way Git will want it: `section[.subsection].name`.
fn check_key(key: &str) -> Result<()> {
    let refuse = |why: &str| {
        Err(Error::Refused(format!(
            "“{key}” isn't a setting name: {why}"
        )))
    };
    let Some((section, rest)) = key.split_once('.') else {
        return refuse("it needs a section, a dot and a name, like core.editor");
    };
    let name = rest.rsplit('.').next().unwrap_or(rest);
    if section.is_empty()
        || !section
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return refuse("the section takes only letters, digits and dashes");
    }
    if name.is_empty()
        || !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return refuse("the name starts with a letter and takes only letters, digits and dashes");
    }
    if key.contains('\n') {
        return refuse("it has a line break");
    }
    Ok(())
}

impl Repository {
    /// Every setting Git reads in this repository, in the order it reads
    /// them (so later lines win).
    pub fn config_entries(&self) -> Result<Vec<ConfigEntry>> {
        let git = self.git();
        let output = git.run(
            &git.command(["config", "--list", "--show-origin", "--show-scope", "-z"])
                .cwd(self.root()),
        )?;
        Ok(parse_entries(&output.stdout, self.root()))
    }

    /// The line `entry` stands for, if it's still there.
    fn still_there(&self, entry: &ConfigEntry) -> Result<()> {
        let now = self.config_entries()?;
        if now
            .iter()
            .any(|e| e.file == entry.file && e.key == entry.key && e.value == entry.value)
        {
            Ok(())
        } else {
            Err(Error::Refused(format!(
                "{} changed since Bonsai read it. Look again and retry.",
                entry.key
            )))
        }
    }

    fn config_file_git(&self, file: &std::path::Path, args: &[&str]) -> Result<()> {
        let git = self.git();
        let mut all = vec!["config".to_owned(), "--file".to_owned()];
        all.push(file.to_string_lossy().into_owned());
        all.extend(args.iter().map(|s| (*s).to_owned()));
        let output = git.run_unchecked(&git.command(all).cwd(self.root()))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(Error::Refused(format!(
                "Git couldn't change {}: {}",
                file.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }

    /// Changes `entry`'s value in the file it's written in, leaving other
    /// lines for the same key alone.
    pub fn change_config_entry(&self, entry: &ConfigEntry, value: &str) -> Result<()> {
        let file = entry
            .file
            .as_deref()
            .ok_or_else(|| Error::Refused("This setting isn't kept in a file.".into()))?;
        if value.contains('\n') {
            return Err(Error::Refused("A setting's value can't span lines.".into()));
        }
        self.still_there(entry)?;
        match &entry.value {
            // `--fixed-value` replaces only lines with exactly this value.
            Some(old) => self.config_file_git(
                file,
                &["--fixed-value", "--replace-all", &entry.key, value, old],
            ),
            // A bare `name` line has no value to match (and `--fixed-value`
            // crashes on one in git 2.43), so it must be the key's only line.
            None if entry.editable(&self.config_entries()?) => {
                self.config_file_git(file, &["--replace-all", &entry.key, value])
            }
            None => Err(Error::Refused(format!(
                "{} is set more than once in {}; change it there.",
                entry.key,
                file.display()
            ))),
        }
    }

    /// Removes `entry`'s line from the file it's written in.
    pub fn remove_config_entry(&self, entry: &ConfigEntry) -> Result<()> {
        let file = entry
            .file
            .as_deref()
            .ok_or_else(|| Error::Refused("This setting isn't kept in a file.".into()))?;
        self.still_there(entry)?;
        match &entry.value {
            Some(old) => {
                self.config_file_git(file, &["--fixed-value", "--unset-all", &entry.key, old])
            }
            None if entry.editable(&self.config_entries()?) => {
                self.config_file_git(file, &["--unset-all", &entry.key])
            }
            None => Err(Error::Refused(format!(
                "{} is set more than once in {}; change it there.",
                entry.key,
                file.display()
            ))),
        }
    }

    /// Adds a setting line. Other lines for the key stay, so for a
    /// single-value key the new one (read last in its file) wins there.
    pub fn add_config_entry(&self, scope: NewSettingScope, key: &str, value: &str) -> Result<()> {
        let key = key.trim();
        check_key(key)?;
        if value.contains('\n') {
            return Err(Error::Refused("A setting's value can't span lines.".into()));
        }
        let git = self.git();
        let scope = match scope {
            NewSettingScope::Local => "--local",
            NewSettingScope::Global => "--global",
        };
        let output = git.run_unchecked(
            &git.command(["config", scope, "--add", key, value])
                .cwd(self.root()),
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(Error::Refused(format!(
                "Git couldn't add {key}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scopes_files_bare_names_and_later_lines() {
        let output = b"system\0file:/etc/gitconfig\0core.pager\nless\0\
local\0file:.git/config\0core.bare\nfalse\0\
local\0file:.git/config\0core.sparse\0\
command\0command line:\0core.pager\ncat\0";
        let entries = parse_entries(output, std::path::Path::new("/repo"));
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].scope, ConfigScope::System);
        assert!(entries[0].set_again);
        assert_eq!(
            entries[1].file.as_deref(),
            Some(std::path::Path::new("/repo/.git/config"))
        );
        assert_eq!(entries[2].value, None);
        assert_eq!(entries[2].shown_value(), "true");
        assert_eq!(entries[3].scope, ConfigScope::Command);
        assert_eq!(entries[3].file, None);
        assert!(!entries[3].set_again);
    }

    #[test]
    fn hides_secrets_and_flags_programs() {
        let entry = |key: &str, value: &str| ConfigEntry {
            scope: ConfigScope::Local,
            file: None,
            key: key.into(),
            value: Some(value.into()),
            set_again: false,
        };
        assert_eq!(
            entry(
                "http.https://x.com/.extraheader",
                "Authorization: Bearer abc"
            )
            .shown_value(),
            "Authorization: ***"
        );
        assert_eq!(
            entry("remote.origin.url", "https://me:tok@x.com/a.git").shown_value(),
            "https://***@x.com/a.git"
        );
        assert!(entry("alias.up", "!git pull").runs_program());
        assert!(!entry("alias.st", "status").runs_program());
        assert!(entry("core.sshcommand", "ssh -i k").runs_program());
        assert!(!entry("core.fsmonitor", "true").runs_program());
        assert!(entry("core.fsmonitor", "/usr/bin/watch").runs_program());
        assert!(entry("filter.lfs.smudge", "git-lfs smudge").runs_program());
        assert!(!entry("user.name", "Ada").runs_program());
    }

    #[test]
    fn checks_keys() {
        assert!(check_key("core.editor").is_ok());
        assert!(check_key("url.https://x.com/.insteadof").is_ok());
        assert!(check_key("editor").is_err());
        assert!(check_key("core.1x").is_err());
        assert!(check_key("co re.x").is_err());
    }
}
