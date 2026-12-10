//! A temporary object directory, so trial merges leave nothing behind.

use std::path::PathBuf;

use crate::{Error, Repository, Result};

/// A temporary object directory for trial merges, reading the
/// repository's objects through an alternate, so nothing is left behind.
pub(crate) struct ScratchObjects {
    dir: PathBuf,
    objects: String,
}

impl ScratchObjects {
    pub(crate) fn new(repository: &Repository, git: &crate::Git) -> Result<Self> {
        let objects = git
            .run(
                &git.command([
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ])
                .cwd(repository.root()),
            )?
            .stdout_lossy()
            .trim_end_matches(['\n', '\r'])
            .to_owned();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bonsai-trial-objects-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("info")).map_err(|source| Error::Io {
            path: dir.clone(),
            source,
        })?;
        // The variable splits on colons unless the path is C-quoted.
        let objects = if objects.contains([':', ';', '"', '\\']) {
            format!("\"{}\"", objects.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            objects
        };
        Ok(Self { dir, objects })
    }

    /// `git` with every command it runs using this store.
    pub(crate) fn on(&self, git: crate::Git) -> crate::Git {
        git.with_env("GIT_OBJECT_DIRECTORY", self.dir.as_os_str())
            .with_env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.objects)
    }

    pub(crate) fn apply(&self, command: crate::GitCommand) -> crate::GitCommand {
        command
            .env("GIT_OBJECT_DIRECTORY", self.dir.as_os_str())
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.objects)
    }
}

impl Drop for ScratchObjects {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
