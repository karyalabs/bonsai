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
