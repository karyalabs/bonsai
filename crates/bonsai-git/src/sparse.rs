//! Sparse checkout: only some folders of a large repository on disk, the
//! rest left out of the working tree (CONTEXT.md: Sparse checkout).
//!
//! Bonsai uses Git's cone mode, where each entry is a folder and the files at
//! the top of the repository are always there.

use crate::{Error, GitVersion, Repository, Result};

/// `--sparse-index` arrived in Git 2.32, on `sparse-checkout init`.
pub const SPARSE_INDEX_SINCE: GitVersion = GitVersion::new(2, 32, 0);
/// Before Git 2.35, `sparse-checkout set` took no options: cone mode and
/// the sparse index are chosen with `init`.
const SET_OPTIONS_SINCE: GitVersion = GitVersion::new(2, 35, 0);

/// Whether the working tree is sparse, and which folders it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SparseCheckout {
    pub enabled: bool,
    /// The folders checked out, relative to the root, without a trailing
    /// slash. Empty with `enabled` means only the top-level files.
    pub folders: Vec<String>,
    /// Whether the patterns are folders (cone mode). Bonsai only edits
    /// those; other patterns are shown as they are.
    pub cone: bool,
    /// Whether the index keeps left-out folders as one entry each
    /// (`index.sparse`), which makes status and commits faster.
    pub sparse_index: bool,
}

impl Repository {
    fn sparse_git<I, S>(&self, args: I) -> Result<crate::Output>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.git().run(&self.git().command(args).cwd(self.root()))
    }

    /// The working tree's sparse checkout, read from `core.sparseCheckout`
    /// and `git sparse-checkout list`.
    pub fn sparse_checkout(&self) -> Result<SparseCheckout> {
        let enabled = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--bool", "core.sparseCheckout"])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.stdout_lossy().trim() == "true");
        if !enabled {
            return Ok(SparseCheckout {
                cone: true,
                ..SparseCheckout::default()
            });
        }
        let flag = |key: &str| {
            self.git()
                .run_unchecked(
                    &self
                        .git()
                        .command(["config", "--bool", key])
                        .cwd(self.root()),
                )
                .is_ok_and(|output| output.stdout_lossy().trim() == "true")
        };
        let cone = flag("core.sparseCheckoutCone");
        let list = self.sparse_git(["sparse-checkout", "list"])?;
        let text = list.stdout_lossy();
        Ok(SparseCheckout {
            enabled,
            folders: if cone {
                parse_sparse_list(&text)
            } else {
                text.lines()
                    .map(|line| line.trim_end_matches('\r'))
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_owned)
                    .collect()
            },
            cone,
            sparse_index: flag("index.sparse"),
        })
    }

    /// Checks out only `folders` (and the top-level files), turning sparse
    /// checkout on if it is off. Files in other folders leave the working
    /// tree but stay in history.
    ///
    /// `sparse_index` turns the sparse index on or off (Git 2.32 and later);
    /// `None` leaves it as it is.
    ///
    /// Git keeps changed files in folders left out; then this fails with
    /// a message naming them, though the rest has been applied.
    /// Ignored files there Git would delete, so with any, this fails
    /// first, naming them, and nothing is applied.
    pub fn set_sparse_folders(&self, folders: &[String], sparse_index: Option<bool>) -> Result<()> {
        let current = self.sparse_checkout()?;
        if current.enabled && !current.cone {
            return Err(Error::Refused(
                "This sparse checkout uses patterns, not folders. Check out everything first, then choose folders."
                    .to_owned(),
            ));
        }
        let version = self.git().version();
        let index_flag = sparse_index
            .filter(|_| version >= SPARSE_INDEX_SINCE)
            .map(|on| {
                if on {
                    "--sparse-index"
                } else {
                    "--no-sparse-index"
                }
                .to_owned()
            });
        // Git deletes each folder left out whole, ignored files and all,
        // with a sparse index or without.
        let lost = self.ignored_outside(&without_nested(folders))?;
        if !lost.is_empty() {
            let shown: Vec<&str> = lost.iter().take(3).map(String::as_str).collect();
            let more = lost.len().saturating_sub(shown.len());
            return Err(Error::Refused(format!(
                "Folders you left out hold ignored files, which Git would delete for good\n{}{}. Move them somewhere safe, or delete them with Remove Ignored Files, then apply again.",
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                },
            )));
        }
        let mut args = vec!["sparse-checkout".to_owned(), "set".to_owned()];
        if version >= SET_OPTIONS_SINCE {
            args.push("--cone".to_owned());
            args.extend(index_flag);
        } else if !(current.enabled
            && current.cone
            && sparse_index.is_none_or(|on| on == current.sparse_index))
        {
            // Older Git: `init` chooses cone mode and the index. With a
            // cone checkout already there, it keeps its folders.
            let mut init = vec![
                "sparse-checkout".to_owned(),
                "init".to_owned(),
                "--cone".to_owned(),
            ];
            init.extend(index_flag);
            self.sparse_git(init)?;
        }
        args.push("--".to_owned());
        args.extend(without_nested(folders));
        // Git's own words, so the kept files can be read from them.
        let output = self.git().run(
            &self
                .git()
                .command(args)
                .cwd(self.root())
                .env("LC_ALL", "C")
                .env("LANGUAGE", "C"),
        )?;
        let kept = kept_paths(&String::from_utf8_lossy(&output.stderr));
        if !kept.is_empty() {
            let shown: Vec<&str> = kept.iter().take(3).map(String::as_str).collect();
            let more = kept.len().saturating_sub(shown.len());
            return Err(Error::Refused(format!(
                "Git kept {} changed file{} in folders you left out\n{}{}. Commit or discard the changes, then apply again to leave them out too.",
                kept.len(),
                if kept.len() == 1 { "" } else { "s" },
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                },
            )));
        }
        Ok(())
    }

    /// Ignored files and folders on disk that Git would delete with only
    /// `folders` checked out: those in a folder with tracked
    /// files that is left out whole. A folder Git doesn't track, such as
    /// build output at the top, stays whatever is chosen.
    fn ignored_outside(&self, folders: &[String]) -> Result<Vec<String>> {
        let ignored = self.sparse_git([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ])?;
        let ignored = ignored.stdout_lossy();
        let mut tracked = std::collections::HashMap::<String, bool>::new();
        let mut lost = Vec::new();
        // Finder writes these in any folder it opens; nobody misses one.
        let finder = |path: &str| path.rsplit('/').next() == Some(".DS_Store");
        for path in ignored
            .split('\0')
            .filter(|path| !path.is_empty() && !finder(path))
        {
            let Some(folder) = left_out_folder(path.trim_end_matches('/'), folders) else {
                continue;
            };
            let has_tracked = if let Some(known) = tracked.get(folder) {
                *known
            } else {
                let listed =
                    self.sparse_git(["--literal-pathspecs", "ls-files", "-z", "--", folder])?;
                let found = !listed.stdout.is_empty();
                tracked.insert(folder.to_owned(), found);
                found
            };
            if has_tracked {
                lost.push(path.to_owned());
            }
        }
        Ok(lost)
    }

    /// Checks every file out again and turns sparse checkout off.
    pub fn disable_sparse_checkout(&self) -> Result<()> {
        self.sparse_git(["sparse-checkout", "disable"])?;
        Ok(())
    }

    /// The folders directly inside `folder` in the checked-out commit,
    /// with their full paths.
    pub fn subfolders(&self, folder: &str) -> Result<Vec<String>> {
        let folder = folder.trim_matches('/');
        Ok(self
            .folders_in(&format!("HEAD:{folder}"))?
            .into_iter()
            .map(|name| format!("{folder}/{name}"))
            .collect())
    }

    /// The folders in a tree, leaving out submodules: sparse checkout
    /// never removes those.
    fn folders_in(&self, tree: &str) -> Result<Vec<String>> {
        let output = self.sparse_git(["ls-tree", "-d", "-z", tree])?;
        Ok(output
            .stdout_lossy()
            .split('\0')
            .filter_map(|entry| {
                let (meta, name) = entry.split_once('\t')?;
                (meta.split(' ').nth(1) == Some("tree")).then(|| name.to_owned())
            })
            .collect())
    }

    /// The folders at the top of the checked-out commit, which a sparse
    /// checkout chooses from.
    pub fn top_level_folders(&self) -> Result<Vec<String>> {
        self.folders_in("HEAD")
    }
}

/// `folders` without trailing slashes, and without any inside another
/// one listed, which cone mode would check out anyway.
#[must_use]
pub fn without_nested(folders: &[String]) -> Vec<String> {
    let folders: Vec<&str> = folders
        .iter()
        .map(|folder| folder.trim_matches('/'))
        .filter(|folder| !folder.is_empty())
        .collect();
    let mut kept: Vec<String> = Vec::new();
    for folder in &folders {
        let inside_another = folders.iter().any(|other| {
            folder
                .strip_prefix(other)
                .is_some_and(|rest| rest.starts_with('/'))
        });
        if !inside_another && !kept.iter().any(|k| k == folder) {
            kept.push((*folder).to_owned());
        }
    }
    kept
}

/// The outermost folder holding `path` that cone mode leaves out whole
/// with only `folders` checked out: one that is neither inside a chosen
/// folder nor on the way to one. `None` when `path` stays, as files at
/// the top and beside a chosen folder's parents do.
fn left_out_folder<'a>(path: &'a str, folders: &[String]) -> Option<&'a str> {
    path.match_indices('/')
        .map(|(end, _)| &path[..end])
        .find(|folder| {
            !folders.iter().any(|chosen| {
                let inside = |inner: &str, outer: &str| {
                    inner
                        .strip_prefix(outer)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                };
                inside(folder, chosen) || inside(chosen, folder)
            })
        })
}

/// The paths `sparse-checkout set` says it left in place because they
/// have changes.
fn kept_paths(stderr: &str) -> Vec<String> {
    let mut lines = stderr
        .lines()
        .skip_while(|line| !line.contains("were left despite sparse patterns"));
    if lines.next().is_none() {
        return Vec::new();
    }
    lines
        .map(str::trim)
        .take_while(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The folders in `git sparse-checkout list`'s output; names Git quoted
/// (with quotes, tabs or newlines in them) are unquoted.
#[must_use]
pub fn parse_sparse_list(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .map(|line| crate::patch::unquote(line).trim_matches('/').to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{parse_sparse_list, without_nested};

    #[test]
    fn reads_kept_paths_and_quoted_names() {
        let stderr = "warning: The following paths are not up to date and were left despite sparse patterns:\n\tlibs/net/lib.rs\n\tlibs/a b.rs\n\nAfter fixing the above paths, you may want to run `git sparse-checkout reapply`.\n";
        assert_eq!(
            super::kept_paths(stderr),
            ["libs/net/lib.rs", "libs/a b.rs"]
        );
        assert_eq!(super::kept_paths(""), Vec::<String>::new());
        assert_eq!(
            parse_sparse_list("\"q\\\"uote\"\nmy dir\n"),
            ["q\"uote", "my dir"]
        );
    }

    #[test]
    fn finds_the_folder_left_out_whole() {
        let chosen = ["app".to_owned(), "libs/core".to_owned()];
        let left_out = |path| super::left_out_folder(path, &chosen);
        assert_eq!(left_out("docs/api/.env"), Some("docs"));
        assert_eq!(left_out("libs/net/tls/out"), Some("libs/net"));
        assert_eq!(left_out("apple/.env"), Some("apple"));
        assert_eq!(left_out("target"), None);
        assert_eq!(left_out("libs/.env"), None);
        assert_eq!(left_out("app/x/.env"), None);
        assert_eq!(left_out("libs/core/.env"), None);
    }

    #[test]
    fn drops_folders_inside_chosen_ones() {
        let folders = ["libs/core", "libs/", "app", "libs-old", "app"].map(str::to_owned);
        assert_eq!(without_nested(&folders), ["libs", "app", "libs-old"]);
    }

    #[test]
    fn reads_the_folder_list() {
        assert_eq!(
            parse_sparse_list("app\nlibs/core/\n\n"),
            ["app", "libs/core"]
        );
        assert_eq!(parse_sparse_list(""), Vec::<String>::new());
    }
}
