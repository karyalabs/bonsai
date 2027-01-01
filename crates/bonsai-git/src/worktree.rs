//! Staging, unstaging, discarding and ignoring work tree changes.

use std::{
    ffi::OsString,
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
};

use crate::{Error, Repository, Result};

/// How to ignore a path (CONTEXT.md: Ignore).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IgnoreRule {
    /// Exactly this file or folder, anchored at the work tree root.
    Path(PathBuf),
    /// Every file with this extension (without the dot), anywhere.
    Extension(String),
    /// Everything inside this folder, anchored at the root.
    Folder(PathBuf),
}

impl IgnoreRule {
    /// The `.gitignore` line for this rule, with special characters escaped.
    #[must_use]
    pub fn pattern(&self) -> String {
        match self {
            Self::Path(path) => format!("/{}", escape(&slashed(path))),
            Self::Extension(extension) => format!("*.{}", escape(extension)),
            Self::Folder(path) => format!("/{}/", escape(slashed(path).trim_end_matches('/'))),
        }
    }
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Escapes the characters `.gitignore` treats specially. Every pattern
/// starts with `/` or `*.`, so a leading `#` or `!` never needs escaping.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '*' | '?' | '[' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    // Trailing spaces are dropped by Git unless escaped.
    if out.ends_with(' ') {
        out.pop();
        out.push_str("\\ ");
    }
    out
}

/// NUL-separated paths for `--pathspec-from-file=- --pathspec-file-nul`.
fn pathspec(paths: &[PathBuf]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend_from_slice(path.as_os_str().as_encoded_bytes());
        bytes.push(0);
    }
    bytes
}

const PATHSPEC_ARGS: [&str; 2] = ["--pathspec-from-file=-", "--pathspec-file-nul"];

impl Repository {
    pub(crate) fn work_tree(&self) -> Result<&Path> {
        self.work_dir()
            .ok_or_else(|| Error::NotARepository(self.git_dir().to_path_buf()))
    }

    pub(crate) fn run_with_paths(&self, args: &[&str], paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let root = self.work_tree()?;
        let mut all: Vec<OsString> = args.iter().map(OsString::from).collect();
        all.extend(PATHSPEC_ARGS.iter().map(OsString::from));
        self.git()
            .run(&self.git().command(all).cwd(root).stdin(pathspec(paths)))?;
        Ok(())
    }

    /// [`Self::run_with_paths`] for files the person chose: names as they
    /// are, not patterns. `report [1].md` would also match `report 1.md`.
    pub(crate) fn run_with_files(&self, args: &[&str], paths: &[PathBuf]) -> Result<()> {
        let mut all = vec!["--literal-pathspecs"];
        all.extend(args);
        self.run_with_paths(&all, paths)
    }

    /// Stages these paths (relative to the work tree), including deletions
    /// and untracked files.
    /// A repository inside this one is left out (see
    /// [`Repository::nested_repositories`]).
    ///
    /// # Errors
    /// When Git can't stage, or only such repositories were asked for.
    pub fn stage(&self, paths: &[PathBuf]) -> Result<()> {
        self.stage_leaving_nested(paths)
    }

    /// Stages every change in the work tree.
    /// Repositories inside this one are left out.
    pub fn stage_all(&self) -> Result<()> {
        self.stage_all_leaving_nested()
    }

    /// Stages every change to a tracked file, leaving untracked files out
    /// (`git add --update`).
    pub fn stage_tracked(&self) -> Result<()> {
        let root = self.work_tree()?;
        self.git()
            .run(&self.git().command(["add", "--update"]).cwd(root))?;
        Ok(())
    }

    /// Unstages these paths, keeping their work tree contents.
    pub fn unstage(&self, paths: &[PathBuf]) -> Result<()> {
        if self.head_is_unborn()? {
            // Nothing to restore from: remove the entries from the index.
            self.run_with_files(&["rm", "--cached", "-r", "-q", "--ignore-unmatch"], paths)
        } else {
            self.run_with_files(&["restore", "--staged"], paths)
        }
    }

    /// Stops tracking these already ignored paths, keeping the files on
    /// disk. The removal is staged, ready to commit.
    pub fn untrack(&self, paths: &[PathBuf]) -> Result<()> {
        // `-f`, since a staged change would otherwise stop the lot (the
        // file on disk stays either way).
        self.run_with_files(&["rm", "--cached", "-f", "-q", "--ignore-unmatch"], paths)
    }

    /// Stops tracking these paths and ignores each one, keeping the files
    /// on disk. The removal is staged, ready to commit.
    pub fn stop_tracking(&self, paths: &[PathBuf]) -> Result<()> {
        self.run_with_files(&["rm", "--cached", "-r", "-q", "--ignore-unmatch"], paths)?;
        for path in paths {
            self.ignore(&IgnoreRule::Path(path.clone()))?;
        }
        Ok(())
    }

    /// Moves or renames the tracked file or folder `from` to `to` (both
    /// relative to the work tree), staged as a rename, making the folders
    /// `to` needs. A change of case alone goes through a temporary name, so
    /// it also works on a disk that ignores case, as macOS's usually does.
    ///
    /// # Errors
    /// When `to` is outside the work tree, the same as `from`, already
    /// taken, or Git can't move it.
    pub fn move_path(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(problem) = move_problem(from, to) {
            return Err(Error::Refused(problem));
        }
        let (from, to) = (tidy_path(from), tidy_path(to));
        let root = self.work_tree()?;
        // On a disk that ignores case, a name that differs only in case
        // (or in Unicode form) is the same entry as `from`.
        let target = std::fs::symlink_metadata(root.join(&to));
        let same_entry = target
            .as_ref()
            .is_ok_and(|meta| same_file(meta, &root.join(&from)));
        if target.is_ok() && !same_entry {
            return Err(Error::Refused(format!("{} already exists.", to.display())));
        }
        let mut folder = root.to_path_buf();
        let mut made = Vec::new();
        for part in to.parent().into_iter().flat_map(Path::components) {
            folder.push(part);
            match std::fs::symlink_metadata(&folder) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(Error::Refused(format!(
                        "{} is a link; give a path in a real folder.",
                        folder.strip_prefix(root).unwrap_or(&folder).display()
                    )));
                }
                Ok(_) => {}
                Err(_) => {
                    std::fs::create_dir(&folder).map_err(|source| Error::Io {
                        path: folder.clone(),
                        source,
                    })?;
                    made.push(folder.clone());
                }
            }
        }
        let moved = if self.has_case_twin(&from)? {
            self.move_in_index(&from, &to, same_entry)
        } else if same_entry || is_case_change(&from, &to) {
            self.move_via_temporary(&from, &to)
        } else {
            self.git_mv(&from, &to)
        };
        if moved.is_err() {
            // Only the folders made here, and only while empty.
            for folder in made.iter().rev() {
                let _ = std::fs::remove_dir(folder);
            }
        }
        moved
    }

    fn git_mv(&self, from: &Path, to: &Path) -> Result<()> {
        self.git().run(
            &self
                .git()
                .command([
                    OsString::from("mv"),
                    "--".into(),
                    from.as_os_str().to_owned(),
                    to.as_os_str().to_owned(),
                ])
                .cwd(self.work_tree()?),
        )?;
        Ok(())
    }

    /// A case-only rename, through a free temporary name.
    fn move_via_temporary(&self, from: &Path, to: &Path) -> Result<()> {
        let root = self.work_tree()?;
        let temporary = (0..100)
            .map(|n| {
                let mut name = from.as_os_str().to_owned();
                name.push(format!(".bonsai-move-{n}"));
                PathBuf::from(name)
            })
            .find(|name| std::fs::symlink_metadata(root.join(name)).is_err())
            .ok_or_else(|| Error::Refused("Couldn't find a free temporary name.".to_owned()))?;
        self.git_mv(from, &temporary)?;
        if let Err(error) = self.git_mv(&temporary, to) {
            if self.git_mv(&temporary, from).is_err() {
                return Err(Error::Refused(format!(
                    "The move stopped halfway: it's now at {}. {error}",
                    temporary.display()
                )));
            }
            return Err(error);
        }
        Ok(())
    }

    /// Whether Git tracks another path that differs from `from` only in
    /// case, on a disk that ignores case: the two share one file there, so
    /// moving that file would take the other one's place too.
    fn has_case_twin(&self, from: &Path) -> Result<bool> {
        let root = self.work_tree()?;
        let ignores_case = self
            .git()
            .run(
                &self
                    .git()
                    .command(["config", "--type=bool", "core.ignorecase"])
                    .cwd(root),
            )
            .is_ok_and(|out| out.stdout_lossy().trim() == "true");
        if !ignores_case {
            return Ok(false);
        }
        let tracked = self.files_at(None)?;
        Ok(case_collisions(&tracked)
            .iter()
            .any(|group| group.iter().any(|path| path == from)))
    }

    /// Moves `from`'s index entries to `to` without touching the shared
    /// file on disk, then writes `to` out. With `same_entry`, `to` is that
    /// shared file as well, so it stays as it is, edits included.
    fn move_in_index(&self, from: &Path, to: &Path, same_entry: bool) -> Result<()> {
        let root = self.work_tree()?;
        let entries = |path: &Path| {
            self.git().run(
                &self
                    .git()
                    .command([
                        OsString::from("--literal-pathspecs"),
                        "ls-files".into(),
                        "-s".into(),
                        "-z".into(),
                        "--".into(),
                        path.as_os_str().to_owned(),
                    ])
                    .cwd(root),
            )
        };
        // The other one of the two: its staged version would be replaced.
        if !entries(to)?.stdout.is_empty() {
            return Err(Error::Refused(format!(
                "Git already tracks {}.",
                to.display()
            )));
        }
        let listed = entries(from)?;
        let mut info = String::new();
        for entry in listed.stdout_lossy().split('\0').filter(|e| !e.is_empty()) {
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let rest = Path::new(path)
                .strip_prefix(from)
                .map_err(|_| Error::Parse(path.to_owned()))?;
            let moved = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
            let mut fields = meta.split(' ');
            let (Some(mode), Some(oid), Some("0")) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(Error::Refused(format!(
                    "{path} has a conflict; resolve it first."
                )));
            };
            let _ = write!(
                info,
                "0 {} 0\t{path}\0{mode} {oid} 0\t{}\0",
                "0".repeat(oid.len()),
                moved.display()
            );
        }
        if info.is_empty() {
            return Err(Error::Refused(format!(
                "Git doesn't track {}.",
                from.display()
            )));
        }
        self.git().run(
            &self
                .git()
                .command(["update-index", "-z", "--index-info"])
                .cwd(root)
                .stdin(info.into_bytes()),
        )?;
        if same_entry {
            return Ok(());
        }
        self.git().run(
            &self
                .git()
                .command([
                    OsString::from("--literal-pathspecs"),
                    "checkout".into(),
                    "--".into(),
                    to.as_os_str().to_owned(),
                ])
                .cwd(root),
        )?;
        Ok(())
    }

    /// Unstages everything but conflicts, which Git would otherwise take
    /// for resolved, markers and all.
    pub fn unstage_all(&self) -> Result<()> {
        let root = self.work_tree()?;
        let args: &[&str] = if self.head_is_unborn()? {
            &["rm", "--cached", "-r", "-q", "--ignore-unmatch", "--", "."]
        } else {
            &["restore", "--staged", "--", "."]
        };
        let names = |filter: &str| -> Result<Vec<PathBuf>> {
            let output = self.git().run(
                &self
                    .git()
                    .command([
                        "diff",
                        "--cached",
                        "--name-only",
                        "-z",
                        "--no-renames",
                        filter,
                    ])
                    .cwd(root),
            )?;
            Ok(output
                .stdout_lossy()
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .collect())
        };
        if !names("--diff-filter=U")?.is_empty() {
            let staged = names("--diff-filter=u")?;
            return if staged.is_empty() {
                Ok(())
            } else {
                self.unstage(&staged)
            };
        }
        self.git().run(&self.git().command(args).cwd(root))?;
        Ok(())
    }

    /// Throws away work tree changes to these tracked paths, restoring the
    /// staged version (or the committed one when nothing is staged).
    ///
    /// # Errors
    /// When Git fails, or something untracked stands where one of them goes:
    /// Git would delete it.
    pub fn discard(&self, paths: &[PathBuf]) -> Result<()> {
        self.refuse_covering(paths, None)?;
        self.run_with_files(&["restore", "--worktree"], paths)
    }

    /// Puts these paths in the work tree back to how `revision` has them,
    /// leaving the index alone, so Changes shows the difference as
    /// unstaged edits.
    pub fn restore_from(&self, revision: &str, paths: &[PathBuf]) -> Result<()> {
        self.refuse_covering(paths, Some(revision))?;
        let source = format!("--source={revision}");
        self.run_with_files(&["restore", source.as_str(), "--worktree"], paths)
    }

    /// [`Self::discard`] for `tracked` files and [`Self::delete_untracked`]
    /// for `untracked` ones, some of which may stand where a tracked one
    /// goes.
    ///
    /// # Errors
    /// As those two.
    pub fn discard_all(&self, tracked: &[PathBuf], untracked: &[PathBuf]) -> Result<()> {
        let (covered, clear): (Vec<PathBuf>, Vec<PathBuf>) = tracked
            .iter()
            .cloned()
            .partition(|path| self.blocked_by(path).is_some() || self.root().join(path).is_dir());
        self.discard(&clear)?;
        self.delete_untracked(untracked)?;
        self.discard(&covered)
    }

    /// Refuses to write `paths`, as the index or `revision` has them, over
    /// a file or link where a folder of theirs goes, or over a folder with
    /// files where a file goes.
    pub(crate) fn refuse_covering(&self, paths: &[PathBuf], revision: Option<&str>) -> Result<()> {
        for path in paths {
            self.refuse_inside_other(path, "try again")?;
            let full = self.root().join(path);
            if !full.symlink_metadata().is_ok_and(|m| m.is_dir()) || !holds_files(&full) {
                continue;
            }
            let mut args: Vec<OsString> = match revision {
                Some(revision) => vec!["ls-tree".into(), "-z".into(), revision.into()],
                None => vec![
                    "--literal-pathspecs".into(),
                    "ls-files".into(),
                    "-s".into(),
                    "-z".into(),
                ],
            };
            args.extend(["--".into(), path.as_os_str().to_owned()]);
            let listed = self.git().run(&self.git().command(args).cwd(self.root()))?;
            // A folder or a submodule belongs there; a file doesn't.
            let file = listed.stdout_lossy().split('\0').any(|entry| {
                entry.starts_with('1')
                    && !entry.starts_with("160000")
                    && entry
                        .split_once('\t')
                        .is_some_and(|(_, name)| Path::new(name) == path)
            });
            if file {
                return Err(Error::Refused(format!(
                    "{0} is a folder now, so the file can't be put back. Move the folder {0} away, then try again.",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    /// Deletes these untracked files from disk.
    pub fn delete_untracked(&self, paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let root = self.work_tree()?;
        // `clean` has no --pathspec-from-file; batches keep argv short.
        // Names as they are, not patterns: `[x].txt` would also match `x.txt`.
        for chunk in paths.chunks(256) {
            let mut args: Vec<OsString> = ["--literal-pathspecs", "clean", "-f", "-q", "--"]
                .iter()
                .map(OsString::from)
                .collect();
            args.extend(chunk.iter().map(|p| p.as_os_str().to_owned()));
            self.git().run(&self.git().command(args).cwd(root))?;
        }
        Ok(())
    }

    /// Appends `rule` to the root `.gitignore`, creating it if needed.
    /// A rule already present is not added twice.
    pub fn ignore(&self, rule: &IgnoreRule) -> Result<()> {
        append_ignore_rule(self.work_tree()?.join(".gitignore"), &rule.pattern())
    }

    /// Adds `rule` to this repository's own `info/exclude`, which works
    /// like `.gitignore` but is never committed: ignored on this computer
    /// only.
    pub fn ignore_locally(&self, rule: &IgnoreRule) -> Result<()> {
        let output = self.git().run(
            &self
                .git()
                .command(["rev-parse", "--git-path", "info/exclude"])
                .cwd(self.root()),
        )?;
        let path = self.root().join(output.stdout_lossy().trim());
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|source| Error::Io {
                path: folder.to_owned(),
                source,
            })?;
        }
        append_ignore_rule(path, &rule.pattern())
    }

    /// Whether HEAD names a branch with no commits yet.
    pub fn head_is_unborn(&self) -> Result<bool> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["rev-parse", "--verify", "--quiet", "HEAD"])
                .cwd(self.root()),
        )?;
        Ok(!output.status.success())
    }
}

/// Whether there is anything but folders in `folder`.
fn holds_files(folder: &Path) -> bool {
    std::fs::read_dir(folder).map_or(true, |entries| {
        entries.flatten().any(|entry| {
            !entry.file_type().is_ok_and(|kind| kind.is_dir()) || holds_files(&entry.path())
        })
    })
}

/// Appends `pattern` to the ignore file at `path`, creating it if needed.
/// A pattern already present is not added twice.
fn append_ignore_rule(path: PathBuf, pattern: &str) -> Result<()> {
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => return Err(Error::Io { path, source }),
    };
    // Only a line ending goes: a trailing escaped space is part of it.
    if existing
        .lines()
        .any(|line| line.trim_end_matches('\r') == pattern)
    {
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
    let separator = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    writeln!(file, "{separator}{pattern}").map_err(|source| Error::Io { path, source })?;
    Ok(())
}

/// `path` without `./` parts.
fn tidy_path(path: &Path) -> PathBuf {
    path.components()
        .filter(|part| !matches!(part, std::path::Component::CurDir))
        .collect()
}

/// Why `from` can't move to `to`, judging by the paths alone.
#[must_use]
pub fn move_problem(from: &Path, to: &Path) -> Option<String> {
    let (from, to) = (tidy_path(from), tidy_path(to));
    let inside = |path: &Path| {
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
    };
    if to.as_os_str().is_empty() {
        return Some("Type the new path.".to_owned());
    }
    if !inside(&from) || !inside(&to) {
        return Some("Give a path inside the repository, without `..`.".to_owned());
    }
    if to
        .components()
        .next()
        .is_some_and(|first| first.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Some("Git keeps its own files in .git.".to_owned());
    }
    if from == to {
        return Some("That's where it is already.".to_owned());
    }
    if to.starts_with(&from) {
        return Some("A folder can't go inside itself.".to_owned());
    }
    None
}

/// Whether `meta` is the entry at `path`, as on a disk that ignores case.
fn same_file(meta: &std::fs::Metadata, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::symlink_metadata(path)
            .is_ok_and(|other| other.dev() == meta.dev() && other.ino() == meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (meta, path);
        false
    }
}

/// Whether `to` differs from `from` only in case.
fn is_case_change(from: &Path, to: &Path) -> bool {
    let (from, to) = (from.to_string_lossy(), to.to_string_lossy());
    from != to && from.to_lowercase() == to.to_lowercase()
}

/// Paths in `paths` (such as Git's tracked files) that differ only in case,
/// in groups. On a disk that ignores case, as macOS's usually does, only
/// one of each group can be checked out, and the others show as changed.
/// Folders that differ only in case are a group of their own; the files
/// in them aren't listed again.
#[must_use]
pub fn case_collisions(paths: &[PathBuf]) -> Vec<Vec<PathBuf>> {
    use std::collections::{BTreeMap, BTreeSet};
    // Keyed by the exact folder, so files in folders that themselves
    // collide count once, as the folders.
    let mut groups: BTreeMap<(String, String), Vec<PathBuf>> = BTreeMap::new();
    let mut folders: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in paths {
        let path = path.to_string_lossy();
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
        groups
            .entry((folder.to_owned(), name.to_lowercase()))
            .or_default()
            .push(PathBuf::from(path.as_ref()));
        for (end, _) in path.match_indices('/') {
            let folder = &path[..end];
            folders
                .entry(folder.to_lowercase())
                .or_default()
                .insert(folder.to_owned());
        }
    }
    let mut collisions: Vec<Vec<PathBuf>> = groups
        .into_values()
        .filter(|paths| paths.len() > 1)
        .collect();
    collisions.extend(
        folders
            .into_values()
            .filter(|names| names.len() > 1)
            .map(|names| names.into_iter().map(PathBuf::from).collect()),
    );
    collisions.sort();
    collisions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_patterns_are_anchored_and_escaped() {
        assert_eq!(
            IgnoreRule::Path("config/.env".into()).pattern(),
            "/config/.env"
        );
        assert_eq!(IgnoreRule::Extension("log".into()).pattern(), "*.log");
        assert_eq!(IgnoreRule::Folder("target/".into()).pattern(), "/target/");
        assert_eq!(
            IgnoreRule::Path("a[1]*.txt".into()).pattern(),
            "/a\\[1]\\*.txt"
        );
        assert_eq!(IgnoreRule::Extension("!x".into()).pattern(), "*.!x");
        assert_eq!(
            IgnoreRule::Path("trailing ".into()).pattern(),
            "/trailing\\ "
        );
    }
}
