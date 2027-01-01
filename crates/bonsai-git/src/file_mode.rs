//! The executable bit of files: on disk, and in the index where Git keeps
//! the mode it commits (`100755` or `100644`).

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

impl Repository {
    /// Makes `paths` executable, or not. Each regular file on disk gets the
    /// bit (read permission decides who may run it), so Changes shows the
    /// mode change like any other edit. The index takes the new mode too
    /// when `staged` asks for it, or when Git ignores modes on disk
    /// (`core.fileMode` false) and so would never see the change.
    /// Symbolic links, folders and submodules are left alone.
    ///
    /// # Errors
    /// Refuses when none of `paths` is a regular file; fails when a file's
    /// permissions or the index can't be changed.
    pub fn set_executable(&self, paths: &[PathBuf], executable: bool, staged: bool) -> Result<()> {
        let root = self.root();
        let files: Vec<&PathBuf> = paths
            .iter()
            .filter(|path| {
                root.join(path)
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_file())
            })
            .collect();
        let tracked = self.regular_index_entries(paths)?;
        if files.is_empty() && tracked.is_empty() {
            return Err(Error::Refused(
                "Only files can be made executable, not folders, links or submodules.".into(),
            ));
        }
        // The index first: if Git can't take it (say, another process holds
        // the index), nothing has changed on disk either.
        let index = staged || cfg!(not(unix)) || !self.file_mode_on_disk();
        if index && !tracked.is_empty() {
            let mut args: Vec<std::ffi::OsString> = vec![
                "update-index".into(),
                if executable {
                    "--chmod=+x"
                } else {
                    "--chmod=-x"
                }
                .into(),
                "--".into(),
            ];
            args.extend(tracked.iter().map(|path| path.as_os_str().to_owned()));
            let git = self.git();
            git.run(&git.command(args).cwd(root))?;
        }
        for path in &files {
            let full = root.join(path);
            set_mode_bit(&full, executable).map_err(|source| Error::Io { path: full, source })?;
        }
        Ok(())
    }

    /// Whether Git reads the executable bit from disk (`core.fileMode`,
    /// on unless set to false).
    fn file_mode_on_disk(&self) -> bool {
        let git = self.git();
        git.run_unchecked(
            &git.command(["config", "--bool", "core.fileMode"])
                .cwd(self.root()),
        )
        .map_or(true, |output| output.stdout_lossy().trim() != "false")
    }

    /// The paths among `paths` that the index holds as regular files, the
    /// only entries `update-index --chmod` changes.
    fn regular_index_entries(&self, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut args: Vec<std::ffi::OsString> = vec![
            "--literal-pathspecs".into(),
            "ls-files".into(),
            "-s".into(),
            "-z".into(),
            "--".into(),
        ];
        args.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        let git = self.git();
        let output = git.run(&git.command(args).cwd(self.root()))?;
        Ok(parse_regular_entries(&output.stdout, paths))
    }
}

/// Whether the file at `path` is a regular file with an executable bit set.
/// `None` for anything else, or anything that can't be read.
#[must_use]
pub fn file_is_executable(path: &Path) -> Option<bool> {
    let metadata = path.symlink_metadata().ok()?;
    metadata.is_file().then(|| is_executable(&metadata))
}

#[cfg(unix)]
pub(crate) fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub(crate) fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn set_mode_bit(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)?.permissions();
    let mode = permissions.mode();
    permissions.set_mode(if executable {
        // Whoever may read it may run it, as `chmod +x` does under a
        // usual umask.
        mode | ((mode & 0o444) >> 2)
    } else {
        mode & !0o111
    });
    std::fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
pub(crate) fn set_mode_bit(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

/// The paths in `ls-files -s -z` output whose entry is a regular file
/// (`100644` or `100755`), stage 0, and one of `asked` (pathspecs can match
/// more, such as a folder's files).
fn parse_regular_entries(output: &[u8], asked: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for record in output.split(|byte| *byte == 0) {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let (meta, path) = (&record[..tab], &record[tab + 1..]);
        let mut fields = meta.split(|byte| *byte == b' ');
        let mode = fields.next().unwrap_or_default();
        let stage = fields.nth(1).unwrap_or_default();
        if !matches!(mode, b"100644" | b"100755") || stage != b"0" {
            continue;
        }
        let path = crate::path::path_from_bytes(path);
        if asked.contains(&path) && !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_asked_regular_stage_zero_entries() {
        let output = b"100644 aaaa 0\trun.sh\0\
120000 bbbb 0\tlink\0\
160000 cccc 0\tvendor/lib\0\
100755 dddd 0\tsrc/tool\0\
100644 eeee 2\tconflicted.txt\0\
100644 ffff 0\tsrc/other\0";
        let asked =
            ["run.sh", "link", "vendor/lib", "src/tool", "conflicted.txt"].map(PathBuf::from);
        assert_eq!(
            parse_regular_entries(output, &asked),
            ["run.sh", "src/tool"].map(PathBuf::from)
        );
    }
}
