//! Getting past the two most common "Git is broken" states: a repository
//! Git won't open because another account owns it, and a lock file left
//! behind by a Git that stopped midway.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{Error, Git, Result};

/// The folder Git named when it refused a repository another account owns:
/// "detected dubious ownership in repository at '…'" (git 2.38 and later)
/// or "unsafe repository ('…' is owned by someone else)" (2.35.2 to 2.37,
/// and Apple's patched 2.32).
#[must_use]
pub fn dubious_ownership(stderr: &str) -> Option<PathBuf> {
    let line = stderr.lines().find(|line| {
        line.contains("detected dubious ownership") || line.contains("unsafe repository ('")
    })?;
    let start = line.find('\'')? + 1;
    let end = line.rfind('\'')?;
    (end > start).then(|| PathBuf::from(&line[start..end]))
}

/// Tells Git to trust `folder` although another account owns it, by adding
/// exactly that folder (never `*`) to `safe.directory` in the user's own
/// settings.
pub fn trust_folder(git: &Git, folder: &Path) -> Result<()> {
    let Some(folder) = folder.to_str() else {
        return Err(Error::Refused(
            "Bonsai can't trust a folder whose name isn't valid text. Add it to safe.directory in Terminal."
                .into(),
        ));
    };
    if folder.is_empty() || folder == "*" {
        return Err(Error::Refused(
            "Bonsai trusts only one folder at a time.".into(),
        ));
    }
    let listed =
        git.run_unchecked(&git.command(["config", "--global", "--get-all", "safe.directory"]))?;
    let listed = listed.stdout_lossy();
    // An empty entry clears the ones before it, so then add it again.
    if !listed.lines().any(str::is_empty) && listed.lines().any(|line| line == folder) {
        return Ok(());
    }
    git.run(&git.command(["config", "--global", "--add", "safe.directory", folder]))?;
    Ok(())
}

/// The lock file a failure names ("Unable to create '…/index.lock': File
/// exists."), if it's still there and inside one of `git_dirs` (the
/// repository's own Git folders). Server output (`remote:` lines) is
/// ignored, so nobody else can point Bonsai at a file.
#[must_use]
pub fn lock_file_in(message: &str, git_dirs: &[&Path]) -> Option<PathBuf> {
    message
        .lines()
        .filter(|line| !line.trim_start().starts_with("remote:"))
        .find_map(|line| {
            let start = line.find("Unable to create '")? + "Unable to create '".len();
            let end = start + line[start..].rfind("': ")?;
            let path = Path::new(&line[start..end]);
            is_lock_in(path, git_dirs).then(|| path.to_path_buf())
        })
}

/// Whether `path` is an existing `*.lock` file inside one of `git_dirs`.
fn is_lock_in(path: &Path, git_dirs: &[&Path]) -> bool {
    use std::path::Component;
    path.is_absolute()
        && path.components().all(|part| {
            matches!(
                part,
                Component::RootDir | Component::Normal(_) | Component::Prefix(_)
            )
        })
        && path.extension().is_some_and(|ext| ext == "lock")
        && path.is_file()
        && path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|parent| {
                git_dirs
                    .iter()
                    .filter_map(|dir| dir.canonicalize().ok())
                    .any(|dir| parent.starts_with(dir))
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

/// Whether a lock file looks free to remove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockCheck {
    /// Old, and nothing has it open.
    Free,
    /// A Git is running somewhere. It may be this repository's, such as a
    /// commit waiting on its editor (which keeps the lock without holding
    /// it open), or an unrelated one; only the person can tell.
    GitRunning,
}

/// Runs `program` with `args`, giving up after a few seconds (`lsof` can
/// hang on an unreachable network drive).
fn run_briefly(program: &str, args: &[&std::ffi::OsStr]) -> Option<std::process::Output> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if started.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Checks a lock file before removing it. Refuses when it isn't a lock in
/// `git_dirs`, is only seconds old (or its age can't be read), or a process
/// has it open: removing a live lock can damage the repository.
pub fn check_lock(lock: &Path, git_dirs: &[&Path]) -> Result<LockCheck> {
    if !is_lock_in(lock, git_dirs) {
        return Err(Error::Refused(format!(
            "{} isn't a lock file of this repository's.",
            lock.display()
        )));
    }
    if lock_age(lock).is_none_or(|age| age < Duration::from_secs(10)) {
        return Err(Error::Refused(
            "The lock file is only seconds old: Git is probably still working. Try again in a moment."
                .into(),
        ));
    }
    let lsof = if Path::new("/usr/sbin/lsof").exists() {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let held = run_briefly(lsof, &["-t".as_ref(), "--".as_ref(), lock.as_os_str()]);
    match held {
        // Exit 0 lists the processes holding it.
        Some(output) if output.status.success() && !output.stdout.is_empty() => {
            return Err(Error::Refused(
                "Git is still writing the lock file. Let it finish, then try again.".into(),
            ));
        }
        // Exit 1 and nothing said: nobody has it open.
        Some(output) if output.status.code() == Some(1) && output.stderr.is_empty() => {}
        // lsof couldn't tell; only whether Git runs is left to go on.
        _ => {}
    }
    let git_running = run_briefly("pgrep", &["-x".as_ref(), "git".as_ref()])
        .is_some_and(|output| output.status.success());
    Ok(if git_running {
        LockCheck::GitRunning
    } else {
        LockCheck::Free
    })
}

/// Removes a lock file after [`check_lock`]. With `anyway`, also when a Git
/// is running somewhere (the person said it isn't this repository's).
pub fn remove_stale_lock(lock: &Path, git_dirs: &[&Path], anyway: bool) -> Result<LockCheck> {
    let check = check_lock(lock, git_dirs)?;
    if check == LockCheck::GitRunning && !anyway {
        return Ok(check);
    }
    std::fs::remove_file(lock).map_err(|source| Error::Io {
        path: lock.to_path_buf(),
        source,
    })?;
    Ok(LockCheck::Free)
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
    fn reads_the_older_refusal() {
        let stderr = "fatal: unsafe repository ('/Users/bob/it's here' is owned by someone else)";
        assert_eq!(
            dubious_ownership(stderr),
            Some(PathBuf::from("/Users/bob/it's here"))
        );
    }

    #[test]
    fn finds_only_this_repositorys_lock_files() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join("it's a repo/.git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let dirs = [git_dir.as_path()];
        let lock = git_dir.join("index.lock");
        let message = format!(
            "fatal: Unable to create '{}': File exists.\n\nAnother git process seems to be running",
            lock.display()
        );
        assert_eq!(lock_file_in(&message, &dirs), None, "not there");
        std::fs::write(&lock, "").unwrap();
        assert_eq!(lock_file_in(&message, &dirs), Some(lock.clone()));
        assert_eq!(
            lock_file_in(&format!("remote: {message}"), &dirs),
            None,
            "from the server"
        );
        let outside = dir.path().join("Cargo.lock");
        std::fs::write(&outside, "").unwrap();
        let sneaky = format!(
            "Unable to create '{}/../../Cargo.lock': File exists.",
            git_dir.display()
        );
        assert_eq!(lock_file_in(&sneaky, &dirs), None, "climbs out");
        let other = format!("Unable to create '{}': File exists.", outside.display());
        assert_eq!(lock_file_in(&other, &dirs), None, "not in the Git folder");

        // Fresh locks are left alone.
        assert!(check_lock(&lock, &dirs).is_err());
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
        if std::process::Command::new("lsof")
            .arg("-v")
            .output()
            .is_err()
        {
            eprintln!("skipped the held-open check: no lsof here");
            return;
        }
        // So are ones a process holds open, however old.
        let held = std::fs::File::open(&lock).unwrap();
        assert!(check_lock(&lock, &dirs).is_err());
        drop(held);
        // Other tests may be running Git, so either answer is right here.
        let removed = remove_stale_lock(&lock, &dirs, true).unwrap();
        assert_eq!(removed, LockCheck::Free);
        assert!(!lock.exists());
    }
}
