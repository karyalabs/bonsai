//! Sharing commit notes (`git notes`) through a remote. Git fetches and
//! pushes branches and tags but never notes, so notes added on one
//! computer stay there. Getting notes fetches the remote's into
//! `refs/remote-notes/<remote>/…`, out of the way (outside `refs/notes/`,
//! so a `notes.displayRef` glob doesn't show them twice), and merges them into
//! yours; sending gets first, then pushes the merged notes.
//!
//! When both sides changed the same note, the two versions are merged
//! line by line and both sides' new lines are kept, as `git merge-file
//! --union` does. Git's own `cat_sort_uniq` would sort the note's lines.

use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{CancelToken, Error, Progress, Repository, Result};

/// What getting notes did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotesGot {
    /// The remote has no notes.
    NoneThere,
    /// Yours already had all of them.
    UpToDate,
    /// Some were new; `combined` notes were changed on both sides and
    /// now hold both versions' lines.
    Merged { combined: usize },
}

impl Repository {
    /// The notes ref Git reads and writes (`git notes get-ref`), usually
    /// `refs/notes/commits`.
    ///
    /// # Errors
    /// When Git can't tell.
    pub fn notes_ref(&self) -> Result<String> {
        let git = self.git();
        let output = git.run(&git.command(["notes", "get-ref"]).cwd(self.root()))?;
        Ok(output.stdout_lossy().trim().to_owned())
    }

    /// Whether this repository has any notes to send.
    ///
    /// # Errors
    /// When Git can't read refs.
    pub fn has_notes(&self) -> Result<bool> {
        let notes = self.notes_ref()?;
        Ok(self.resolve(&notes)?.is_some())
    }

    fn resolve(&self, name: &str) -> Result<Option<String>> {
        let git = self.git();
        let output = git.run_unchecked(
            &git.command([
                "rev-parse",
                "-q",
                "--verify",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ])
            .cwd(self.root()),
        )?;
        let oid = output.stdout_lossy().trim().to_owned();
        Ok((output.status.success() && !oid.is_empty()).then_some(oid))
    }

    /// Fetches `remote`'s notes and merges them into yours.
    ///
    /// # Errors
    /// When the remote can't be reached, or the notes can't be merged.
    pub fn get_notes(
        &self,
        remote: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<NotesGot> {
        let notes = self.notes_ref()?;
        let Some(tracking) = remote_notes_ref(remote, &notes) else {
            return Err(Error::Refused(format!(
                "Notes in {notes} can't be shared; only notes under refs/notes/ can."
            )));
        };
        let fetched = self.network_in_c(
            vec![
                "fetch".into(),
                "--progress".into(),
                "--no-tags".into(),
                "--no-write-fetch-head".into(),
                "--no-recurse-submodules".into(),
                "--".into(),
                remote.into(),
                format!("+{notes}:{tracking}").into(),
            ],
            progress,
            cancel,
        );
        match fetched {
            Err(Error::Failed { record }) if record.stderr.contains("couldn't find remote ref") => {
                return Ok(NotesGot::NoneThere);
            }
            fetched => fetched?,
        }
        let result = self.merge_notes(&notes, &tracking)?;
        self.keep_notes_on_rewrite(&notes)?;
        Ok(result)
    }

    /// Gets `remote`'s notes, then sends yours (with theirs merged in).
    /// Returns what getting did.
    ///
    /// # Errors
    /// When there are no notes, the remote can't be reached, or someone
    /// sent notes in between.
    pub fn send_notes(
        &self,
        remote: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<NotesGot> {
        let notes = self.notes_ref()?;
        if self.resolve(&notes)?.is_none() {
            return Err(Error::Refused(
                "There are no notes to send. Add one with Add Note in a commit's details."
                    .to_owned(),
            ));
        }
        // Someone may send notes between getting and pushing: get again.
        for _ in 0..3 {
            let got = self.get_notes(remote, progress.clone(), cancel.clone())?;
            let pushed = self.network_in_c(
                vec![
                    "push".into(),
                    "--progress".into(),
                    "--no-recurse-submodules".into(),
                    "--".into(),
                    remote.into(),
                    format!("{notes}:{notes}").into(),
                ],
                progress.clone(),
                cancel.clone(),
            );
            match pushed {
                Ok(()) => {
                    self.keep_notes_on_rewrite(&notes)?;
                    return Ok(got);
                }
                Err(error) if error.sync_failure() == Some(crate::SyncFailure::Rejected) => {}
                Err(error) => return Err(error),
            }
        }
        // Not the push's own message: that one offers to pull the branch.
        Err(Error::Refused(format!(
            "Someone keeps sending notes to {remote} at the same time. Send Notes again in a moment."
        )))
    }

    /// Merges the notes at `theirs` into `notes`.
    fn merge_notes(&self, notes: &str, theirs: &str) -> Result<NotesGot> {
        let Some(their_tip) = self.resolve(theirs)? else {
            return Ok(NotesGot::NoneThere);
        };
        let git = self.git();
        let Some(our_tip) = self.resolve(notes)? else {
            // No notes here yet: take theirs as they are.
            git.run(
                &git.command(["update-ref", notes, &their_tip, ""])
                    .cwd(self.root()),
            )?;
            return Ok(NotesGot::Merged { combined: 0 });
        };
        let contained = git.run_unchecked(
            &git.command(["merge-base", "--is-ancestor", &their_tip, &our_tip])
                .cwd(self.root()),
        )?;
        if contained.status.success() {
            return Ok(NotesGot::UpToDate);
        }
        // A notes merge Bonsai started and didn't finish (it was stopped)
        // is cleared; anyone else's is left to them.
        let marker = self.git_path("bonsai-notes-merge")?;
        let in_progress = self.pseudo_ref_exists("NOTES_MERGE_REF", true)?;
        if in_progress && marker.exists() {
            let _ = git.run_unchecked(
                &git.command(["notes", "--ref", notes, "merge", "--abort"])
                    .cwd(self.root()),
            );
        } else if in_progress {
            return Err(Error::Refused(
                "A notes merge started with git notes merge is still in progress here. Finish it with git notes merge --commit, or stop it with --abort, then try again."
                    .to_owned(),
            ));
        }
        std::fs::write(&marker, b"").map_err(|source| Error::Io {
            path: marker.clone(),
            source,
        })?;
        let merged = git.run_unchecked(
            &git.command([
                "notes",
                "--ref",
                notes,
                "merge",
                "--quiet",
                "--strategy=manual",
                theirs,
            ])
            .cwd(self.root()),
        )?;
        if merged.status.success() {
            let _ = std::fs::remove_file(&marker);
            return Ok(NotesGot::Merged { combined: 0 });
        }
        let worktree = self.git_path("NOTES_MERGE_WORKTREE")?;
        // Exit 1 with a partial merge commit means conflicts; anything else
        // (no identity, a merge in another worktree) is a real failure,
        // even though Git may have written conflict files already.
        if merged.status.code() != Some(1)
            || !self.pseudo_ref_exists("NOTES_MERGE_PARTIAL", false)?
        {
            let _ = git.run_unchecked(
                &git.command(["notes", "--ref", notes, "merge", "--abort"])
                    .cwd(self.root()),
            );
            let _ = std::fs::remove_file(&marker);
            return Err(Error::Failed {
                record: Box::new(merged.record),
            });
        }
        let conflicted: Vec<String> = std::fs::read_dir(&worktree)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        if conflicted.is_empty() {
            let _ = git.run_unchecked(
                &git.command(["notes", "--ref", notes, "merge", "--abort"])
                    .cwd(self.root()),
            );
            let _ = std::fs::remove_file(&marker);
            return Err(Error::Failed {
                record: Box::new(merged.record),
            });
        }
        let combined = self
            .combine_conflicts(&worktree, &conflicted, &our_tip, &their_tip)
            .and_then(|combined| {
                git.run(
                    &git.command(["notes", "--ref", notes, "merge", "--commit"])
                        .cwd(self.root()),
                )?;
                Ok(combined)
            });
        let _ = std::fs::remove_file(&marker);
        if combined.is_err() {
            let _ = git.run_unchecked(
                &git.command(["notes", "--ref", notes, "merge", "--abort"])
                    .cwd(self.root()),
            );
        }
        let combined = combined?;
        // Committing runs the notes through line-ending and attribute
        // filters (`* text=auto` turns CRLF into LF): put back any that
        // came out different.
        for (object, text) in &combined {
            let blob = git.run(
                &git.command(["hash-object", "-w", "--no-filters", "--stdin"])
                    .cwd(self.root())
                    .stdin(text.clone()),
            )?;
            let blob = blob.stdout_lossy().trim().to_owned();
            let stored = git.run_unchecked(
                &git.command(["notes", "--ref", notes, "list", object])
                    .cwd(self.root()),
            )?;
            if stored.stdout_lossy().trim() != blob {
                git.run(
                    &git.command(["notes", "--ref", notes, "add", "-f", "-C", &blob, object])
                        .cwd(self.root()),
                )?;
            }
        }
        Ok(NotesGot::Merged {
            combined: combined.len(),
        })
    }

    /// Runs a fetch or push with Git's messages in English: whether the
    /// remote has notes, and whether a push lost a race, are read from them.
    fn network_in_c(
        &self,
        args: Vec<OsString>,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let git = self.git();
        let command = git
            .command(args)
            .cwd(self.root())
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C");
        git.run(&crate::sync::with_progress(command, progress, cancel))?;
        Ok(())
    }

    /// Whether `name` (a pseudo-ref such as `NOTES_MERGE_REF`) exists.
    /// Asked of Git, since with the reftable format these aren't files.
    fn pseudo_ref_exists(&self, name: &str, symbolic: bool) -> Result<bool> {
        let git = self.git();
        let args: Vec<&str> = if symbolic {
            vec!["symbolic-ref", "-q", name]
        } else {
            vec!["rev-parse", "-q", "--verify", name]
        };
        let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
        Ok(output.status.success())
    }

    /// Rewrites each conflicted note in `worktree` as both sides' lines,
    /// merged against the notes both started from. A note one side
    /// removed keeps the other side's changed version, as Git wrote it.
    fn combine_conflicts(
        &self,
        worktree: &Path,
        conflicted: &[String],
        ours: &str,
        theirs: &str,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let git = self.git();
        let base =
            git.run_unchecked(&git.command(["merge-base", ours, theirs]).cwd(self.root()))?;
        let base = base.stdout_lossy().trim().to_owned();
        let our_notes = self.note_blobs(ours)?;
        let their_notes = self.note_blobs(theirs)?;
        let base_notes = if base.is_empty() {
            HashMap::new()
        } else {
            self.note_blobs(&base)?
        };
        let folder = self
            .git_dir()
            .join(format!("bonsai-notes-{}", std::process::id()));
        let result = (|| {
            let mut combined = Vec::new();
            for object in conflicted {
                let (Some(our_blob), Some(their_blob)) =
                    (our_notes.get(object), their_notes.get(object))
                else {
                    continue;
                };
                // A binary note can't be merged by line: keep the version
                // Git wrote, which is ours.
                let Some(text) = self.union_merge(
                    &folder,
                    base_notes.get(object).map(String::as_str),
                    our_blob,
                    their_blob,
                )?
                else {
                    continue;
                };
                let path = worktree.join(object);
                std::fs::write(&path, &text).map_err(|source| Error::Io { path, source })?;
                combined.push((object.clone(), text));
            }
            Ok(combined)
        })();
        let _ = std::fs::remove_dir_all(&folder);
        result
    }

    /// The note blobs in a notes commit, by the object each annotates.
    /// Notes trees fan out into folders (`ab/cdef…`) once they grow.
    fn note_blobs(&self, commit: &str) -> Result<HashMap<String, String>> {
        let git = self.git();
        let output = git.run(
            &git.command(["ls-tree", "-r", "-z", "--end-of-options", commit])
                .cwd(self.root()),
        )?;
        let mut blobs = HashMap::new();
        for entry in output.stdout.split(|byte| *byte == 0) {
            let entry = String::from_utf8_lossy(entry);
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut meta = meta.split_whitespace();
            if meta.nth(1) != Some("blob") {
                continue;
            }
            let Some(oid) = meta.next() else {
                continue;
            };
            blobs.insert(path.replace('/', ""), oid.to_owned());
        }
        Ok(blobs)
    }

    /// `git merge-file --union` of three blobs, as text, or `None` when
    /// they can't be merged by line (binary).
    fn union_merge(
        &self,
        folder: &Path,
        base: Option<&str>,
        ours: &str,
        theirs: &str,
    ) -> Result<Option<Vec<u8>>> {
        let git = self.git();
        std::fs::create_dir_all(folder).map_err(|source| Error::Io {
            path: folder.to_path_buf(),
            source,
        })?;
        let mut files: Vec<PathBuf> = Vec::new();
        for (name, oid) in [
            ("base", base),
            ("ours", Some(ours)),
            ("theirs", Some(theirs)),
        ] {
            let bytes = match oid {
                Some(oid) => {
                    git.run(&git.command(["cat-file", "blob", oid]).cwd(self.root()))?
                        .stdout
                }
                None => Vec::new(),
            };
            let path = folder.join(name);
            std::fs::write(&path, bytes).map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
            files.push(path);
        }
        let mut args: Vec<OsString> = vec!["merge-file".into(), "-p".into(), "--union".into()];
        // Ours, base, theirs.
        args.extend([&files[1], &files[0], &files[2]].map(|path| path.as_os_str().to_owned()));
        let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
        // A union merge never leaves conflicts; anything else failed.
        Ok(output.status.success().then_some(output.stdout))
    }

    /// Makes amending and rebasing carry notes over to the new commits
    /// (`notes.rewriteRef`), which Git otherwise doesn't do. Only set here,
    /// and only when nothing is set.
    fn keep_notes_on_rewrite(&self, notes: &str) -> Result<()> {
        let git = self.git();
        let set = git.run_unchecked(
            &git.command(["config", "--get-all", "notes.rewriteRef"])
                .cwd(self.root()),
        )?;
        if set.status.success() {
            return Ok(());
        }
        git.run(
            &git.command(["config", "--local", "notes.rewriteRef", notes])
                .cwd(self.root()),
        )?;
        Ok(())
    }
}

/// Where `remote`'s copy of the notes at `notes` is kept:
/// `refs/notes/commits` from origin goes to
/// `refs/remote-notes/origin/commits`.
fn remote_notes_ref(remote: &str, notes: &str) -> Option<String> {
    let name = notes.strip_prefix("refs/notes/")?;
    Some(format!("refs/remote-notes/{remote}/{name}"))
}
