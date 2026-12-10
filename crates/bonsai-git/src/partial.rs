//! Partial clones (`clone --filter=blob:none`) download file contents as
//! Git needs them. Before going offline, or to stop waiting on the network,
//! the missing contents can be downloaded up front: for one branch's
//! history, or for everything, which makes the clone a full one again.

use std::ffi::OsString;

use crate::{CancelToken, Error, Oid, Progress, Repository, Result, sync::with_progress};

/// What a partial clone lacks, and where it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingFiles {
    /// The remotes Git downloads missing contents from, in the order it
    /// tries them.
    pub remotes: Vec<String>,
    pub objects: Vec<Oid>,
    /// Whether `objects` is all of it. A clone that also left folders on
    /// the server (`--filter=tree:0`) only shows what those folders hold
    /// once they are downloaded.
    pub complete: bool,
}

/// Objects asked for in one fetch, so a big history doesn't make one
/// enormous request.
const BATCH: usize = 50_000;

/// Rounds of listing and downloading before giving up: each round reveals
/// one more level of folders a treeless clone left on the server.
const MAX_ROUNDS: usize = 256;

/// `git backfill` downloads missing file versions grouped by path, so the
/// server can send each file's versions as changes to one another: often
/// far less than asking for them by name.
pub const BACKFILL_SINCE: crate::GitVersion = crate::GitVersion::new(2, 49, 0);

/// `git backfill` takes revisions other than `HEAD` (2.55).
const BACKFILL_REVISIONS_SINCE: crate::GitVersion = crate::GitVersion::new(2, 55, 0);

impl Repository {
    /// The remotes a partial clone downloads missing contents from
    /// (`remote.<name>.promisor`, or the older `extensions.partialClone`),
    /// empty for a full clone.
    ///
    /// # Errors
    /// When Git can't read the configuration.
    pub fn promisor_remotes(&self) -> Result<Vec<String>> {
        let git = self.git();
        // Read as text: `--type=bool` fails outright on one bad value,
        // which Git itself shrugs off. Exits 1 when nothing matches.
        let output = git.run_unchecked(
            &git.command(["config", "--get-regexp", r"^remote\..*\.promisor$"])
                .cwd(self.root()),
        )?;
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(Error::Failed {
                record: Box::new(output.record),
            });
        }
        // The last value of a key wins, as in Git.
        let mut remotes: Vec<String> = Vec::new();
        for line in output.stdout_lossy().lines() {
            let (key, value) = line.trim_end().split_once(' ').unwrap_or((line, ""));
            let Some(name) = key
                .strip_prefix("remote.")
                .and_then(|key| key.strip_suffix(".promisor"))
            else {
                continue;
            };
            remotes.retain(|remote| remote != name);
            if config_true(value) {
                remotes.push(name.to_owned());
            }
        }
        if let Some(name) = self.partial_clone_extension()?
            && !remotes.contains(&name)
        {
            remotes.push(name);
        }
        Ok(remotes)
    }

    fn partial_clone_extension(&self) -> Result<Option<String>> {
        let git = self.git();
        let output = git.run_unchecked(
            &git.command(["config", "--get", "extensions.partialclone"])
                .cwd(self.root()),
        )?;
        let name = output.stdout_lossy().trim().to_owned();
        Ok((output.status.success() && !name.is_empty()).then_some(name))
    }

    /// Whether every remote's filter leaves only file contents behind, so
    /// one listing finds everything missing.
    fn filters_only_files(&self, remotes: &[String]) -> Result<bool> {
        let git = self.git();
        for remote in remotes {
            let output = git.run_unchecked(
                &git.command([
                    "config".to_owned(),
                    "--get".to_owned(),
                    format!("remote.{remote}.partialclonefilter"),
                ])
                .cwd(self.root()),
            )?;
            let filter = output.stdout_lossy().trim().to_owned();
            if output.status.success() && !filter.is_empty() && !filter.starts_with("blob:") {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The contents missing from the history of `revisions`, or from
    /// everything the repository keeps (branches, tags, remote branches,
    /// reflogs and the index) when `revisions` is empty. `None` for a full
    /// clone.
    ///
    /// # Errors
    /// When Git can't walk the history, or it was cancelled.
    pub fn missing_files(
        &self,
        revisions: &[String],
        cancel: Option<CancelToken>,
    ) -> Result<Option<MissingFiles>> {
        let remotes = self.promisor_remotes()?;
        if remotes.is_empty() {
            return Ok(None);
        }
        let complete = self.filters_only_files(&remotes)?;
        let git = self.git();
        let mut args: Vec<OsString> = vec![
            "rev-list".into(),
            "--objects".into(),
            "--no-object-names".into(),
            // Lists what is missing instead of downloading it.
            "--missing=print".into(),
        ];
        if revisions.is_empty() {
            // What `git gc` keeps, so a full clone can still be packed.
            args.extend([
                "--all".into(),
                "--reflog".into(),
                "--indexed-objects".into(),
            ]);
        } else {
            args.push("--end-of-options".into());
            args.extend(revisions.iter().map(OsString::from));
        }
        args.push("--".into());
        // Streamed: a whole history's object list can be gigabytes, and
        // only the missing ones are kept.
        let mut stream = git.stream(&git.command(args).cwd(self.root()))?;
        let mut objects = Vec::new();
        while let Some(record) = stream.next_record(b'\n')? {
            if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            if let Some(oid) = record.strip_prefix(b"?") {
                objects.push(Oid::new(String::from_utf8_lossy(oid).trim()));
            }
        }
        Ok(Some(MissingFiles {
            remotes,
            objects,
            complete,
        }))
    }

    /// Downloads `missing` the way Git does when it needs a file, only all
    /// at once, trying each remote in turn.
    ///
    /// # Errors
    /// When no remote can be reached or will send them.
    pub fn download_missing(
        &self,
        missing: &MissingFiles,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let mut last_error = None;
        for remote in &missing.remotes {
            match self.download_from(remote, &missing.objects, progress.clone(), cancel.clone()) {
                Ok(()) => return Ok(()),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => last_error = Some(error),
            }
        }
        last_error.map_or(Ok(()), Err)
    }

    fn download_from(
        &self,
        remote: &str,
        objects: &[Oid],
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        for batch in objects.chunks(BATCH) {
            let mut stdin = String::new();
            for oid in batch {
                stdin.push_str(oid.as_str());
                stdin.push('\n');
            }
            let git = self.git();
            // The same fetch Git makes for a missing file.
            let command = git
                .command([
                    "-c",
                    "fetch.negotiationAlgorithm=noop",
                    "fetch",
                    "--progress",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--recurse-submodules=no",
                    "--filter=blob:none",
                    "--stdin",
                    "--",
                    remote,
                ])
                .cwd(self.root())
                .stdin(stdin.into_bytes());
            match git.run(&with_progress(command, progress.clone(), cancel.clone())) {
                Err(Error::Failed { record }) if record.stderr.contains("not our ref") => {
                    return Err(Error::Refused(format!(
                        "{remote} no longer has some of the missing files, so they can't be downloaded. They may belong to commits that were removed from it, which only your reflog still mentions."
                    )));
                }
                result => {
                    result?;
                }
            }
        }
        Ok(())
    }

    /// Downloads everything missing from the history of `revisions` (or
    /// from everything, when empty), listing again after each download
    /// until nothing is: a treeless clone reveals a folder's contents only
    /// once the folder is downloaded.
    ///
    /// # Errors
    /// When a download fails, or stops making progress.
    pub fn download_history(
        &self,
        revisions: &[String],
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        self.backfill(revisions, progress.clone(), cancel.clone())?;
        let mut last: Option<Vec<Oid>> = None;
        for _ in 0..MAX_ROUNDS {
            let Some(missing) = self.missing_files(revisions, cancel.clone())? else {
                return Ok(());
            };
            if missing.objects.is_empty() {
                return Ok(());
            }
            if last.as_ref() == Some(&missing.objects) {
                return Err(Error::Refused(
                    "The server didn't send some files, so they are still missing. Try again later."
                        .to_owned(),
                ));
            }
            self.download_missing(&missing, progress.clone(), cancel.clone())?;
            last = Some(missing.objects);
        }
        Err(Error::Refused(
            "Some files are still missing after many downloads. Try again.".to_owned(),
        ))
    }

    /// Downloads what `revisions` (everything, when empty) lack with `git
    /// backfill`, where this Git has it and can cover them, for a clone that
    /// left only file contents on the server: folders it would fetch one by
    /// one. Anything it can't do or leaves behind is downloaded by name
    /// after, so a failure here only costs time.
    fn backfill(
        &self,
        revisions: &[String],
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let Some(args) = backfill_args(self.git().version(), revisions) else {
            return Ok(());
        };
        let remotes = self.promisor_remotes()?;
        if remotes.is_empty() || !self.filters_only_files(&remotes)? {
            return Ok(());
        }
        if let Some(progress) = &progress {
            progress(crate::CloneProgress {
                phase: "Downloading file versions by path".to_owned(),
                percent: None,
                done: None,
                total: None,
            });
        }
        let git = self.git();
        let command = with_progress(git.command(args).cwd(self.root()), progress, cancel);
        // A failure is in the command log; the download by name that
        // follows gets what it left.
        match git.run(&command) {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            _ => Ok(()),
        }
    }

    /// Downloads everything a partial clone lacks and makes it a full
    /// clone, which never needs the network to read its history.
    ///
    /// # Errors
    /// When the download fails, something is still missing after it, or
    /// Git keeps treating the clone as partial.
    pub fn make_full_clone(
        &self,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let remotes = self.promisor_remotes()?;
        if remotes.is_empty() {
            return Ok(());
        }
        // Returns only once nothing is missing: without the settings below
        // Git would no longer fetch what is.
        self.download_history(&[], progress, cancel)?;
        let mut keys: Vec<String> = remotes
            .iter()
            .flat_map(|remote| {
                [
                    format!("remote.{remote}.promisor"),
                    format!("remote.{remote}.partialclonefilter"),
                ]
            })
            .collect();
        if self.partial_clone_extension()?.is_some() {
            keys.push("extensions.partialclone".to_owned());
        }
        let git = self.git();
        for key in keys {
            let output = git.run_unchecked(
                &git.command(["config".to_owned(), "--unset-all".to_owned(), key])
                    .cwd(self.root()),
            )?;
            // 5: the key wasn't set here.
            if !output.status.success() && output.status.code() != Some(5) {
                return Err(Error::Failed {
                    record: Box::new(output.record),
                });
            }
        }
        let still = self.promisor_remotes()?;
        if !still.is_empty() {
            return Err(Error::Refused(format!(
                "Everything is downloaded, but Git still treats the clone as partial: {} is set up as a partial clone source outside this repository's settings.",
                still.join(", ")
            )));
        }
        Ok(())
    }
}

/// The `git backfill` arguments for downloading what `revisions` (all
/// when empty) lack with this Git: `None` when it can't help. Before 2.55
/// it only downloads `HEAD`'s, which still leaves less to fetch by name.
fn backfill_args(version: crate::GitVersion, revisions: &[String]) -> Option<Vec<OsString>> {
    if version < BACKFILL_SINCE {
        return None;
    }
    // Every path, also outside a sparse checkout: the counts shown before
    // downloading are for all of them.
    let mut args: Vec<OsString> = vec!["backfill".into(), "--no-sparse".into()];
    if version >= BACKFILL_REVISIONS_SINCE {
        if revisions.is_empty() {
            args.push("--all".into());
        } else if revisions != ["HEAD"] {
            args.extend(revisions.iter().map(OsString::from));
        }
        return Some(args);
    }
    revisions
        .iter()
        .any(|revision| revision == "HEAD")
        .then_some(args)
}

/// Whether a config value means true, the way Git reads booleans.
fn config_true(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    // A key with no `=` at all is true.
    matches!(value.as_str(), "" | "true" | "yes" | "on")
        || value.parse::<i64>().is_ok_and(|number| number != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GitVersion;

    fn args(minor: u32, revisions: &[&str]) -> Option<String> {
        let revisions: Vec<String> = revisions.iter().map(|r| (*r).to_owned()).collect();
        backfill_args(GitVersion::new(2, minor, 0), &revisions).map(|args| {
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
    }

    #[test]
    fn backfills_what_each_git_can() {
        assert_eq!(args(48, &["HEAD"]), None);
        assert_eq!(args(49, &["HEAD"]).as_deref(), Some("backfill --no-sparse"));
        // Only HEAD's before 2.55, then the rest by name.
        assert_eq!(
            args(54, &["HEAD", "refs/remotes/origin/main"]).as_deref(),
            Some("backfill --no-sparse")
        );
        assert_eq!(args(54, &[]), None);
        assert_eq!(args(54, &["refs/heads/side"]), None);
        assert_eq!(
            args(55, &["HEAD", "refs/remotes/origin/main"]).as_deref(),
            Some("backfill --no-sparse HEAD refs/remotes/origin/main")
        );
        assert_eq!(args(55, &[]).as_deref(), Some("backfill --no-sparse --all"));
    }
}
