//! Resolutions Git remembers (`rerere`): telling which conflicts Git filled
//! in from an earlier resolution, and forgetting ones that were wrong.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{Error, Repository, Result};

/// `args`, then `path`.
fn with_path(args: &[&str], path: &Path) -> Vec<OsString> {
    let mut all: Vec<OsString> = args.iter().map(OsString::from).collect();
    all.push(path.as_os_str().to_owned());
    all
}

impl Repository {
    /// Where Git keeps something under its directory, shared between
    /// worktrees where Git shares it (`git rev-parse --git-path`).
    pub(crate) fn git_path(&self, name: &str) -> Result<PathBuf> {
        let output = self.git().run(
            &self
                .git()
                .command(["rev-parse", "--path-format=absolute", "--git-path", name])
                .cwd(self.root()),
        )?;
        Ok(PathBuf::from(output.stdout_lossy().trim()))
    }

    /// Whether rerere is on here, so Git records and replays resolutions.
    #[must_use]
    pub fn rerere_enabled(&self) -> bool {
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--type=bool", "--get", "rerere.enabled"])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.record.stdout.trim() == "true")
            // Unset, Git turns it on when an rr-cache folder exists.
            || self.git_path("rr-cache").is_ok_and(|cache| cache.is_dir())
                && self
                    .git()
                    .run_unchecked(
                        &self
                            .git()
                            .command(["config", "--get", "rerere.enabled"])
                            .cwd(self.root()),
                    )
                    .is_ok_and(|output| output.record.stdout.trim().is_empty())
    }

    /// The ID Git files the conflict in `path` under in its rerere cache:
    /// a hash over each conflict's two sides, smaller first, rebuilt from
    /// the index the way rerere does. `None` when the file isn't
    /// conflicted or has no conflicting text.
    fn conflict_id(&self, path: &Path) -> Result<Option<String>> {
        let listed = self.git().run(
            &self
                .git()
                .command(with_path(&["ls-files", "--unmerged", "-z", "--"], path))
                .cwd(self.root()),
        )?;
        // `mode oid stage\tpath\0` for each stage there is.
        let mut stages: [Option<String>; 3] = [None, None, None];
        for entry in listed.stdout_lossy().split('\0') {
            let Some((meta, _)) = entry.split_once('\t') else {
                continue;
            };
            let mut fields = meta.split_whitespace().skip(1);
            if let (Some(oid), Some(stage)) = (fields.next(), fields.next())
                && let Ok(stage @ 1..=3) = stage.parse::<usize>()
            {
                stages[stage - 1] = Some(oid.to_owned());
            }
        }
        if stages[1].is_none() || stages[2].is_none() {
            return Ok(None);
        }
        let dir = tempfile_dir()?;
        let mut files = Vec::new();
        for (i, stage) in stages.iter().enumerate() {
            let file = dir.join(format!("stage{}", i + 1));
            let bytes = match stage {
                Some(oid) => {
                    self.git()
                        .run(
                            &self
                                .git()
                                .command(["cat-file", "blob", oid])
                                .cwd(self.root()),
                        )?
                        .stdout
                }
                None => Vec::new(),
            };
            std::fs::write(&file, bytes).map_err(|source| Error::Io {
                path: file.clone(),
                source,
            })?;
            files.push(file);
        }
        let merged = self.git().run_unchecked(
            &self
                .git()
                .command([
                    OsString::from("merge-file"),
                    OsString::from("-p"),
                    files[1].clone().into_os_string(),
                    files[0].clone().into_os_string(),
                    files[2].clone().into_os_string(),
                ])
                .cwd(self.root()),
        );
        let _ = std::fs::remove_dir_all(&dir);
        let text = String::from_utf8_lossy(&merged?.stdout).into_owned();
        let sha256 = self
            .git()
            .run(
                &self
                    .git()
                    .command(["rev-parse", "--show-object-format"])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            == "sha256";
        Ok(rerere_id(&text, sha256))
    }

    /// Whether Git filled the conflicted file at `path` in from a
    /// resolution it remembered: rerere is on, and its cache has a
    /// resolution for this conflict.
    ///
    /// # Errors
    /// When Git can't read the conflict.
    pub fn is_remembered_resolution(&self, path: &Path) -> Result<bool> {
        if !self.rerere_enabled() {
            return Ok(false);
        }
        let Some(id) = self.conflict_id(path)? else {
            return Ok(false);
        };
        Ok(has_postimage(&self.git_path("rr-cache")?.join(id)))
    }

    /// Forgets the remembered resolution for `path` and puts the conflict
    /// back in the file, markers and all, so it can be resolved again.
    /// Changes made to the file since are replaced. Git brings back a
    /// conflict already marked resolved too, from its record of it.
    ///
    /// # Errors
    /// When Git can't forget it or restore the conflict.
    pub fn forget_resolution(&self, path: &Path) -> Result<()> {
        self.git().run(
            &self
                .git()
                .command(with_path(
                    &["--literal-pathspecs", "rerere", "forget", "--"],
                    path,
                ))
                .cwd(self.root()),
        )?;
        self.git().run(
            &self
                .git()
                .command(with_path(
                    &["--literal-pathspecs", "checkout", "--merge", "--"],
                    path,
                ))
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// How many resolutions Git remembers here.
    ///
    /// # Errors
    /// When Git's directory can't be found.
    pub fn remembered_resolution_count(&self) -> Result<usize> {
        let Ok(entries) = std::fs::read_dir(self.git_path("rr-cache")?) else {
            return Ok(0);
        };
        Ok(entries
            .flatten()
            .filter(|entry| has_postimage(&entry.path()))
            .count())
    }

    /// Forgets every resolution Git remembers here, with `git rerere gc`
    /// told to keep none.
    ///
    /// # Errors
    /// When Git refuses.
    pub fn forget_all_resolutions(&self) -> Result<()> {
        self.git().run(
            &self
                .git()
                .command([
                    "-c",
                    "gc.rerereResolved=now",
                    "-c",
                    "gc.rerereUnresolved=now",
                    "rerere",
                    "gc",
                ])
                .cwd(self.root()),
        )?;
        Ok(())
    }
}

/// Whether an rr-cache entry holds a resolution: `postimage`, or a
/// variant's `postimage.N`.
fn has_postimage(entry: &Path) -> bool {
    std::fs::read_dir(entry).is_ok_and(|files| {
        files.flatten().any(|file| {
            let name = file.file_name();
            let name = name.to_string_lossy();
            name == "postimage" || name.starts_with("postimage.")
        })
    })
}

/// A private scratch folder.
fn tempfile_dir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "bonsai-rerere-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).map_err(|source| Error::Io {
        path: dir.clone(),
        source,
    })?;
    Ok(dir)
}

/// rerere's ID for a file with conflict markers: for each conflict, its
/// two sides (the base left out), smaller first, each followed by a NUL,
/// hashed together. `None` when there are no conflicts.
#[must_use]
pub fn rerere_id(text: &str, sha256: bool) -> Option<String> {
    use sha1::Digest as _;
    let mut sides: Vec<(String, String)> = Vec::new();
    for segment in crate::parse_conflicts(text) {
        if let crate::Segment::Conflict(conflict) = segment {
            let (mut one, mut two) = (conflict.ours.concat(), conflict.theirs.concat());
            if one.as_bytes() > two.as_bytes() {
                std::mem::swap(&mut one, &mut two);
            }
            sides.push((one, two));
        }
    }
    if sides.is_empty() {
        return None;
    }
    let feed = |update: &mut dyn FnMut(&[u8])| {
        for (one, two) in &sides {
            update(one.as_bytes());
            update(b"\0");
            update(two.as_bytes());
            update(b"\0");
        }
    };
    let hex = |bytes: &[u8]| {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
    };
    Some(if sha256 {
        let mut hasher = sha2::Sha256::new();
        feed(&mut |bytes| hasher.update(bytes));
        hex(&hasher.finalize())
    } else {
        let mut hasher = sha1::Sha1::new();
        feed(&mut |bytes| hasher.update(bytes));
        hex(&hasher.finalize())
    })
}
