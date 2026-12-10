//! Getting past the two most common "Git is broken" states: a repository
//! Git won't open because another account owns it, and a lock file left
//! behind by a Git that stopped midway.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{Error, Git, Result};

/// The folder Git named in a "detected dubious ownership" failure.
#[must_use]
pub fn dubious_ownership(stderr: &str) -> Option<PathBuf> {
    let line = stderr
        .lines()
        .find(|line| line.contains("detected dubious ownership"))?;
    let start = line.find('\'')? + 1;
    let end = line.rfind('\'')?;
    (end > start).then(|| PathBuf::from(&line[start..end]))
}

/// Tells Git to trust `folder` although another account owns it, by adding
/// exactly that folder (never `*`) to `safe.directory` in the user's own
/// settings.
pub fn trust_folder(git: &Git, folder: &Path) -> Result<()> {
    let folder = folder.to_string_lossy();
    if folder.is_empty() || folder == "*" {
        return Err(Error::Refused(
            "Bonsai trusts only one folder at a time.".into(),
        ));
    }
    let listed =
        git.run_unchecked(&git.command(["config", "--global", "--get-all", "safe.directory"]))?;
    if listed.stdout_lossy().lines().any(|line| line == folder) {
        return Ok(());
    }
    git.run(&git.command([
        "config",
        "--global",
        "--add",
        "safe.directory",
        folder.as_ref(),
    ]))?;
    Ok(())
}

/// A lock file Git names in a failure such as "Unable to create
/// '…/index.lock': File exists.", if it's still there.
#[must_use]
pub fn lock_file_in(message: &str) -> Option<PathBuf> {
    message.split('\'').skip(1).step_by(2).find_map(|quoted| {
        let path = Path::new(quoted);
        (path.is_absolute()
            && path.extension().is_some_and(|ext| ext == "lock")
            && path.components().any(|part| part.as_os_str() == ".git")
            && path.is_file())
        .then(|| path.to_path_buf())
    })
}

/// How long ago a lock file was made.
#[must_use]
pub fn lock_age(lock: &Path) -> Option<Duration> {
    std::fs::metadata(lock)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
}

/// Whether a process has `lock` open (Git keeps its lock files open while
/// it writes them). Without `lsof`, whether any `git` is running at all.
fn lock_in_use(lock: &Path) -> bool {
    match std::process::Command::new("lsof")
        .arg("-t")
        .arg("--")
        .arg(lock)
        .output()
    {
        Ok(output) => !output.stdout.is_empty(),
        Err(_) => std::process::Command::new("pgrep")
            .args(["-x", "git"])
            .output()
            .is_ok_and(|output| output.status.success()),
    }
}

/// Removes a lock file a Git that stopped midway left behind. Refuses while
/// a process has it open, or when it's only seconds old: removing a live
/// lock can damage the repository.
pub fn remove_stale_lock(lock: &Path) -> Result<()> {
    if lock_file_in(&format!("'{}'", lock.display())).is_none() {
        return Err(Error::Refused(format!(
            "{} isn't a Git lock file Bonsai can remove.",
            lock.display()
        )));
    }
    if lock_age(lock).is_some_and(|age| age < Duration::from_secs(10)) {
        return Err(Error::Refused(
            "The lock file is only seconds old: Git is probably still working. Try again in a moment."
                .into(),
        ));
    }
    if lock_in_use(lock) {
        return Err(Error::Refused(
            "Git is still using the lock file (in Terminal, an editor or another app). Let it finish, then try again."
                .into(),
        ));
    }
    std::fs::remove_file(lock).map_err(|source| Error::Io {
        path: lock.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_untrusted_folder() {
        let stderr = "fatal: detected dubious ownership in repository at '/Volumes/Shared/my repo'\nTo add an exception for this directory, call:\n\n\tgit config --global --add safe.directory '/Volumes/Shared/my repo'\n";
        assert_eq!(
            dubious_ownership(stderr),
            Some(PathBuf::from("/Volumes/Shared/my repo"))
        );
        assert_eq!(dubious_ownership("fatal: not a git repository"), None);
    }

    #[test]
    fn finds_only_existing_git_lock_files() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        std::fs::create_dir(&git_dir).unwrap();
        let lock = git_dir.join("index.lock");
        let message = format!("fatal: Unable to create '{}': File exists.", lock.display());
        assert_eq!(lock_file_in(&message), None, "not there");
        std::fs::write(&lock, "").unwrap();
        assert_eq!(lock_file_in(&message), Some(lock.clone()));
        let elsewhere = dir.path().join("notes.lock");
        std::fs::write(&elsewhere, "").unwrap();
        assert_eq!(
            lock_file_in(&format!("'{}'", elsewhere.display())),
            None,
            "outside .git"
        );
        // Fresh locks are left alone.
        assert!(remove_stale_lock(&lock).is_err());
        assert!(lock.exists());
        // So are ones a process holds open, however old.
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let held = std::fs::File::open(&lock).unwrap();
        if std::process::Command::new("lsof")
            .arg("-v")
            .output()
            .is_ok()
        {
            assert!(remove_stale_lock(&lock).is_err());
        }
        drop(held);
        if std::process::Command::new("lsof")
            .arg("-v")
            .output()
            .is_ok()
        {
            remove_stale_lock(&lock).unwrap();
            assert!(!lock.exists());
        }
    }
}
