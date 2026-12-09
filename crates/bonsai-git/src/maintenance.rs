//! How much room a repository's objects take, and packing them tighter
//! (`git gc`).

use crate::{Repository, Result};

/// What `git count-objects -v` reports, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageStats {
    /// Objects stored one per file.
    pub loose_objects: u64,
    pub loose_bytes: u64,
    /// Objects in pack files.
    pub packed_objects: u64,
    pub packs: u64,
    pub pack_bytes: u64,
    /// Loose objects that are already in a pack.
    pub prunable_objects: u64,
    pub garbage_bytes: u64,
}

impl StorageStats {
    /// Everything the object store takes.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.loose_bytes + self.pack_bytes + self.garbage_bytes
    }

    /// Whether packing would likely help: loose objects, or more than one
    /// pack.
    #[must_use]
    pub fn worth_optimizing(&self) -> bool {
        self.loose_objects > 0 || self.packs > 1 || self.garbage_bytes > 0
    }
}

/// Reads `git count-objects -v`, whose sizes are in KiB.
#[must_use]
pub fn parse_count_objects(text: &str) -> StorageStats {
    let mut stats = StorageStats::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Ok(value) = value.trim().parse::<u64>() else {
            continue;
        };
        match key.trim() {
            "count" => stats.loose_objects = value,
            "size" => stats.loose_bytes = value * 1024,
            "in-pack" => stats.packed_objects = value,
            "packs" => stats.packs = value,
            "size-pack" => stats.pack_bytes = value * 1024,
            "prune-packable" => stats.prunable_objects = value,
            "size-garbage" => stats.garbage_bytes = value * 1024,
            _ => {}
        }
    }
    stats
}

impl Repository {
    /// How much room the object store takes.
    pub fn storage_stats(&self) -> Result<StorageStats> {
        let git = self.git();
        let output = git.run(&git.command(["count-objects", "-v"]).cwd(self.root()))?;
        Ok(parse_count_objects(&output.stdout_lossy()))
    }

    /// Packs loose objects, merges packs and removes unreachable objects
    /// older than Git's grace period, with `git gc`. `thorough` also
    /// recomputes deltas (`--aggressive`), which is slower but smaller.
    pub fn optimize(&self, thorough: bool) -> Result<()> {
        let git = self.git();
        let mut args = vec!["gc", "--quiet"];
        if thorough {
            args.push("--aggressive");
        }
        git.run(&git.command(args).cwd(self.root()))?;
        Ok(())
    }
}

/// What `git fsck` found: see [`Repository::check_objects`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObjectCheck {
    /// Missing or corrupt objects and broken links, as Git words them. Empty
    /// when nothing is damaged.
    pub problems: Vec<String>,
    /// Objects that are intact but malformed, such as a commit with no
    /// author: they're part of the history, so every clone has them.
    pub malformed: Vec<String>,
    /// Lines left out past the limit kept of each kind.
    pub more: usize,
    /// Oddities Git tolerates, such as a malformed date in an old commit.
    pub warnings: Vec<String>,
}

/// At most this many lines of each kind are kept.
const CHECK_LINES: usize = 200;

/// `error in commit <oid>: missingAuthor: …`: Git read the object fine,
/// but it breaks a format rule.
fn is_malformed(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("error in ") else {
        return false;
    };
    let mut words = rest.splitn(3, ' ');
    matches!(words.next(), Some("commit" | "tree" | "tag" | "blob"))
        && words.next().is_some_and(|oid| {
            oid.trim_end_matches(':')
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        })
        && words.next().is_some_and(|message| message.contains(':'))
}

/// Sorts `git fsck --no-dangling --no-progress` output into problems and
/// warnings. `failed` is whether fsck exited with an error.
#[must_use]
pub fn parse_fsck(text: &str, failed: bool) -> ObjectCheck {
    let mut check = ObjectCheck::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let lower = line.to_ascii_lowercase();
        // A broken link's target comes on a line of its own.
        if lower.starts_with("to ")
            && let Some(last) = check.problems.last_mut()
            && last.starts_with("broken link")
        {
            last.push(' ');
            last.push_str(&line);
            continue;
        }
        // Not damage: notes about an unborn HEAD, progress, unreachable
        // leftovers.
        if lower.starts_with("notice:")
            || lower.starts_with("checking ")
            || lower.starts_with("dangling ")
            || lower.starts_with("unreachable ")
        {
            continue;
        }
        let list = if lower.starts_with("warning") {
            &mut check.warnings
        } else if is_malformed(&lower) {
            &mut check.malformed
        } else {
            &mut check.problems
        };
        // Git repeats itself about one bad object.
        if list.contains(&line) {
            continue;
        }
        if list.len() < CHECK_LINES {
            list.push(line);
        } else {
            check.more += 1;
        }
    }
    // An error with nothing recognizable printed is still damage.
    if failed && check.problems.is_empty() && check.malformed.is_empty() {
        check
            .problems
            .push("git fsck reported an error without saying more.".to_owned());
    }
    check
}

impl Repository {
    /// Reads every object and follows every link, to find missing or
    /// corrupt objects, as after a disk error or an interrupted copy
    /// (`git fsck`). Leftover objects nothing points to aren't damage, so
    /// they aren't reported. Reads the whole object store, so it can take
    /// a while.
    ///
    /// # Errors
    /// When Git can't be run, or it was cancelled.
    pub fn check_objects(&self, cancel: Option<crate::CancelToken>) -> Result<ObjectCheck> {
        let git = self.git();
        // Its words are matched, so keep them in English.
        let mut command = git
            .command(["fsck", "--no-dangling", "--no-progress"])
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .cwd(self.root());
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        let output = git.run_unchecked(&command)?;
        let text = format!(
            "{}\n{}",
            output.stdout_lossy(),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(parse_fsck(&text, !output.status.success()))
    }
}
