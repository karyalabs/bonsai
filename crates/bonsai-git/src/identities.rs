//! Folder identities: a name and email Git uses for every repository under
//! a folder, set with `includeIf "gitdir:…"` in the global config
//! (CONTEXT.md: Folder identity).

use std::path::{Path, PathBuf};

use crate::{Error, Git, Result};

/// A name and email for every repository under a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderIdentity {
    /// The folder as the global config names it, such as `~/work/`.
    pub folder: String,
    /// The config file the global config includes for it.
    pub file: PathBuf,
    pub name: Option<String>,
    pub email: Option<String>,
}

/// The config key that includes `file` for repositories under `folder`.
fn include_key(folder: &str) -> String {
    format!("includeIf.gitdir:{folder}.path")
}

/// `folder` as a `gitdir:` pattern: a home folder written with `~`, and a
/// trailing `/` so it matches everything inside.
#[must_use]
pub fn folder_pattern(folder: &str, home: Option<&Path>) -> String {
    let mut folder = folder.trim().to_owned();
    if let Some(home) = home.and_then(Path::to_str)
        && let Some(rest) = folder.strip_prefix(home)
        && (rest.is_empty() || rest.starts_with('/'))
    {
        folder = format!("~{rest}");
    }
    if !folder.ends_with('/') {
        folder.push('/');
    }
    folder
}

/// A file name for a folder's identity, such as `identity-work.gitconfig`.
fn file_name(folder: &str) -> String {
    let slug: String = folder
        .trim_matches(|c| c == '/' || c == '~')
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "home" } else { slug };
    format!("identity-{slug}.gitconfig")
}

/// `path` with a leading `~/` made absolute.
fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

impl Git {
    /// The folder identities in the global config: each `includeIf
    /// "gitdir:…"` whose file sets a name or email.
    ///
    /// # Errors
    /// When Git can't read the global config.
    pub fn folder_identities(&self, home: Option<&Path>) -> Result<Vec<FolderIdentity>> {
        let output = self.run_unchecked(&self.command([
            "config",
            "--global",
            "-z",
            "--get-regexp",
            r"^includeif\.gitdir:.*\.path$",
        ]))?;
        let mut identities = Vec::new();
        for entry in output.stdout_lossy().split('\0') {
            let Some((key, path)) = entry.split_once('\n') else {
                continue;
            };
            let Some(folder) = key
                .strip_prefix("includeif.gitdir:")
                .and_then(|k| k.strip_suffix(".path"))
            else {
                continue;
            };
            let file = expand(path, home);
            let read = |key: &str| {
                let output = self
                    .run_unchecked(&self.command([
                        "config".as_ref(),
                        "-f".as_ref(),
                        file.as_os_str(),
                        "--get".as_ref(),
                        std::ffi::OsStr::new(key),
                    ]))
                    .ok()?;
                let value = output.stdout_lossy().trim().to_owned();
                (output.status.success() && !value.is_empty()).then_some(value)
            };
            let (name, email) = (read("user.name"), read("user.email"));
            if name.is_some() || email.is_some() {
                identities.push(FolderIdentity {
                    folder: folder.to_owned(),
                    file,
                    name,
                    email,
                });
            }
        }
        Ok(identities)
    }

    /// Sets the name and email for repositories under `folder`, in a file
    /// in `dir` that the global config includes. A folder that already has
    /// an identity keeps its file.
    ///
    /// # Errors
    /// When Git can't write either config file.
    pub fn set_folder_identity(
        &self,
        folder: &str,
        name: &str,
        email: &str,
        dir: &Path,
        home: Option<&Path>,
    ) -> Result<FolderIdentity> {
        let folder = folder_pattern(folder, home);
        let existing = self
            .folder_identities(home)?
            .into_iter()
            .find(|identity| identity.folder == folder);
        let file = if let Some(identity) = &existing {
            identity.file.clone()
        } else {
            std::fs::create_dir_all(dir).map_err(|source| Error::Io {
                path: dir.to_owned(),
                source,
            })?;
            dir.join(file_name(&folder))
        };
        for (key, value) in [("user.name", name), ("user.email", email)] {
            self.run(&self.command([
                "config".as_ref(),
                "-f".as_ref(),
                file.as_os_str(),
                key.as_ref(),
                std::ffi::OsStr::new(value),
            ]))?;
        }
        if existing.is_none() {
            self.run(&self.command([
                "config".as_ref(),
                "--global".as_ref(),
                "--add".as_ref(),
                std::ffi::OsStr::new(&include_key(&folder)),
                file.as_os_str(),
            ]))?;
        }
        Ok(FolderIdentity {
            folder,
            file,
            name: Some(name.to_owned()),
            email: Some(email.to_owned()),
        })
    }

    /// Stops using `identity`, deleting its file when it is in `dir`.
    ///
    /// # Errors
    /// When Git can't write the global config.
    pub fn remove_folder_identity(&self, identity: &FolderIdentity, dir: &Path) -> Result<()> {
        let key = include_key(&identity.folder);
        let output = self.run_unchecked(&self.command([
            "config".as_ref(),
            "--global".as_ref(),
            "--unset-all".as_ref(),
            std::ffi::OsStr::new(&key),
        ]))?;
        // 5: the key was already gone.
        if !output.status.success() && output.status.code() != Some(5) {
            return Err(Error::Failed {
                record: Box::new(output.record),
            });
        }
        if identity.file.starts_with(dir) {
            let _ = std::fs::remove_file(&identity.file);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_folders_as_gitdir_patterns() {
        let home = Path::new("/Users/ada");
        assert_eq!(folder_pattern("/Users/ada/work", Some(home)), "~/work/");
        assert_eq!(
            folder_pattern("/Users/adam/x", Some(home)),
            "/Users/adam/x/"
        );
        assert_eq!(folder_pattern("~/oss/", Some(home)), "~/oss/");
        assert_eq!(
            file_name("~/work/client-a/"),
            "identity-work-client-a.gitconfig"
        );
        assert_eq!(file_name("~/"), "identity-home.gitconfig");
    }
}
