//! Moving stashes between computers through a remote. A stash is a commit
//! (with the staged and untracked files as its other parents), so it can
//! be pushed like any commit: under `refs/stashes/<you>/` on the remote,
//! named by your Git email so teammates' stashes stay apart, and out of
//! sight of branches and tags. Another clone of yours fetches those and
//! stores each one it hasn't had in its own stash list. This works with
//! any Git; `git stash export`, new in Git 2.51, isn't needed.

use std::{ffi::OsString, fmt::Write as _};

use crate::{CancelToken, Error, Oid, Progress, Repository, Result};

/// Where sent stashes live on a remote, under a folder for each person.
const SENT: &str = "refs/stashes/";
/// Stashes fetched but not yet stored, while getting them.
const INCOMING: &str = "refs/bonsai/incoming-stashes/";

/// `text` as one ref name component: letters, digits, `.`, `_` and `-`.
fn component(text: &str) -> String {
    let cleaned: String = text
        .trim()
        .to_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                ch
            } else {
                '.'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.');
    let mut out = String::new();
    for ch in cleaned.chars() {
        // `..` isn't allowed in a ref name.
        if !(ch == '.' && out.ends_with('.')) {
            out.push(ch);
        }
    }
    out.trim_end_matches(".lock").to_owned()
}

impl Repository {
    /// Your folder of sent stashes on a remote, from your Git email (or
    /// name): the same on each of your computers.
    fn sent_folder(&self) -> Result<String> {
        let git = self.git();
        for key in ["user.email", "user.name"] {
            let output =
                git.run_unchecked(&git.command(["config", "--get", key]).cwd(self.root()))?;
            let name = component(&output.stdout_lossy());
            if !name.is_empty() {
                return Ok(format!("{SENT}{name}/"));
            }
        }
        Err(Error::Refused(
            "Set your name and email for Git first: sent stashes are kept under them.".to_owned(),
        ))
    }

    /// The file listing stashes this clone sent or got, so one dropped
    /// here isn't stored again. A list rather than refs, so dropping a
    /// stash still lets Git delete it.
    fn got_file(&self) -> Result<std::path::PathBuf> {
        let git = self.git();
        let out = git.run(
            &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .cwd(self.root()),
        )?;
        Ok(std::path::Path::new(out.stdout_lossy().trim())
            .join("bonsai")
            .join("got-stashes"))
    }

    fn got(&self) -> Result<Vec<String>> {
        Ok(std::fs::read_to_string(self.got_file()?)
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect())
    }

    fn mark_got(&self, oids: &[Oid]) -> Result<()> {
        let file = self.got_file()?;
        let io = |source| Error::Io {
            path: file.clone(),
            source,
        };
        let mut text = std::fs::read_to_string(&file).unwrap_or_default();
        for oid in oids {
            if !text.lines().any(|line| line.trim() == oid.as_str()) {
                let _ = writeln!(text, "{}", oid.as_str());
            }
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(io)?;
        }
        // Written aside and moved into place, so a crash can't cut it short.
        let fresh = file.with_extension("new");
        std::fs::write(&fresh, text).map_err(io)?;
        std::fs::rename(&fresh, &file).map_err(io)
    }

    /// Pushes stash `oid` to your folder on `remote`, for another clone of
    /// yours to get. Anyone who can read the remote can read it, with any
    /// untracked files it holds.
    ///
    /// # Errors
    /// When the push fails.
    pub fn send_stash(
        &self,
        remote: &str,
        oid: &Oid,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let folder = self.sent_folder()?;
        self.network(
            vec![
                "push".into(),
                "--progress".into(),
                "--".into(),
                remote.into(),
                format!("{0}:{folder}{0}", oid.as_str()).into(),
            ],
            progress,
            cancel,
        )?;
        // Getting from the same remote later shouldn't bring it back.
        self.mark_got(std::slice::from_ref(oid))
    }

    /// Fetches the stashes you sent to `remote` and stores each one this
    /// clone hasn't had, oldest first so the newest ends on top. Returns
    /// how many it stored; anything there that isn't a stash is skipped.
    ///
    /// # Errors
    /// When the fetch fails or a stash can't be stored.
    pub fn get_stashes(
        &self,
        remote: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<usize> {
        let stored = self.get_stashes_quietly(remote, progress, cancel)?;
        if stored == 0 {
            let folder = self.sent_folder()?;
            return Err(Error::Refused(format!(
                "{remote} has no stashes in {} that this computer hasn't got. Your other computers send them there when they use the same email for Git.",
                folder.trim_end_matches('/')
            )));
        }
        Ok(stored)
    }

    fn get_stashes_quietly(
        &self,
        remote: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<usize> {
        let folder = self.sent_folder()?;
        self.clear_incoming()?;
        let fetched = self.network(
            vec![
                "fetch".into(),
                "--progress".into(),
                "--no-tags".into(),
                "--no-write-fetch-head".into(),
                "--no-recurse-submodules".into(),
                "--".into(),
                remote.into(),
                format!("+{folder}*:{INCOMING}*").into(),
            ],
            progress,
            cancel,
        );
        let stored = fetched.and_then(|()| self.store_incoming());
        let cleared = self.clear_incoming();
        let stored = stored?;
        cleared?;
        Ok(stored)
    }

    /// Deletes the stashes you sent to `remote`, as once your other
    /// clones got them. Returns how many there were. Each clone keeps the
    /// stashes in its own list.
    ///
    /// # Errors
    /// When the remote can't be reached or refuses.
    pub fn remove_sent_stashes(&self, remote: &str) -> Result<usize> {
        let folder = self.sent_folder()?;
        let git = self.git();
        let listed = git.run(
            &git.command([
                OsString::from("ls-remote"),
                "--refs".into(),
                "--".into(),
                remote.into(),
                format!("{folder}*").into(),
            ])
            .cwd(self.root()),
        )?;
        let names: Vec<String> = listed
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.split_once('\t').map(|(_, name)| name.to_owned()))
            .filter(|name| name.starts_with(&folder))
            .collect();
        if names.is_empty() {
            return Ok(0);
        }
        let mut args: Vec<OsString> = vec!["push".into(), "--".into()];
        args.push(remote.into());
        args.extend(names.iter().map(|name| OsString::from(format!(":{name}"))));
        self.network(args, None, None)?;
        Ok(names.len())
    }

    fn refs_under(&self, prefix: &str) -> Result<Vec<Oid>> {
        let git = self.git();
        let output = git.run(
            &git.command(["for-each-ref", "--format=%(objectname)", prefix])
                .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .lines()
            .map(|line| Oid::new(line.trim()))
            .collect())
    }

    fn store_incoming(&self) -> Result<usize> {
        let git = self.git();
        let got = self.got()?;
        let listed = git.run_unchecked(
            &git.command(["log", "-g", "--format=%H", "refs/stash", "--"])
                .cwd(self.root()),
        )?;
        let listed = listed.stdout_lossy();
        let mut incoming: Vec<(i64, Oid, String)> = Vec::new();
        for oid in self.refs_under(INCOMING)? {
            if got.iter().any(|seen| seen == oid.as_str())
                || listed.lines().any(|line| line.trim() == oid.as_str())
            {
                continue;
            }
            // A stash is a commit whose second parent, the staged files,
            // sits on the same commit as it does; skip anything else.
            let parents = git.run_unchecked(
                &git.command([
                    "rev-parse".to_owned(),
                    format!("{}^1^{{commit}}", oid.as_str()),
                    format!("{}^2^1^{{commit}}", oid.as_str()),
                ])
                .cwd(self.root()),
            );
            // And its staged-files commit is named as Git names them.
            let index_subject = git
                .run_unchecked(
                    &git.command([
                        "log".to_owned(),
                        "-1".to_owned(),
                        "--format=%s".to_owned(),
                        format!("{}^2", oid.as_str()),
                        "--".to_owned(),
                    ])
                    .cwd(self.root()),
                )
                .map_or_default(|output| output.stdout_lossy());
            let stash_like = parents.is_ok_and(|output| {
                let text = output.stdout_lossy();
                let mut lines = text.lines();
                output.status.success()
                    && matches!((lines.next(), lines.next()), (Some(a), Some(b)) if a == b)
            }) && index_subject.starts_with("index on ");
            if !stash_like {
                continue;
            }
            let info = git.run(
                &git.command(["log", "-1", "--format=%ct%x00%s", oid.as_str(), "--"])
                    .cwd(self.root()),
            )?;
            let info = info.stdout_lossy();
            let (time, subject) = info.trim_end().split_once('\0').unwrap_or(("0", ""));
            incoming.push((time.parse().unwrap_or(0), oid, subject.to_owned()));
        }
        incoming.sort_by_key(|(time, _, _)| *time);
        for (_, oid, subject) in &incoming {
            let message = if subject.is_empty() { "Stash" } else { subject };
            git.run(
                &git.command(["stash", "store", "-m", message, oid.as_str()])
                    .cwd(self.root()),
            )?;
            self.mark_got(std::slice::from_ref(oid))?;
        }
        Ok(incoming.len())
    }

    fn clear_incoming(&self) -> Result<()> {
        let git = self.git();
        let output = git.run(
            &git.command(["for-each-ref", "--format=delete %(refname)", INCOMING])
                .cwd(self.root()),
        )?;
        let stdin = output.stdout;
        if stdin.is_empty() {
            return Ok(());
        }
        git.run(
            &git.command(["update-ref", "--stdin"])
                .cwd(self.root())
                .stdin(stdin),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::component;

    #[test]
    fn names_a_folder_after_an_email() {
        assert_eq!(
            component("Ada.Park+git@Example.com\n"),
            "ada.park.git.example.com"
        );
        assert_eq!(component("..-x..lock"), "-x");
        assert_eq!(component("Grace Hopper"), "grace.hopper");
        assert_eq!(component("  "), "");
    }
}
