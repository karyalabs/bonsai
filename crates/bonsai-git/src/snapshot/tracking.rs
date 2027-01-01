//! How far each branch is ahead of and behind its upstream.
//!
//! Git walks history to count this, and in a repository with hundreds of
//! branches that takes longer than the rest of a snapshot. The counts
//! follow from the two commits alone, so they are kept, and only branches
//! that moved, or whose upstream did, are counted again.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    sync::PoisonError,
    thread,
};

use super::{
    Oid,
    refs::{self, Refs},
};
use crate::{Repository, Result};

/// A branch's commit and its upstream's.
type Pair = (Oid, Oid);

/// The counts a [`Repository`] keeps from one snapshot to the next.
#[derive(Debug, Default)]
pub(crate) struct Tracked {
    counts: HashMap<Pair, (u32, u32)>,
    /// What else decides which commits a history has.
    shape: String,
}

/// More names than this don't go on one command line.
const MOST_NAMES: usize = 4_000;
/// Fewer branches than this aren't worth another process.
const FEWEST_A_PROCESS: usize = 16;
const PROCESSES: usize = 4;

/// What Git says of a branch and its upstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Track {
    Gone,
    Counted(u32, u32),
}

impl Repository {
    /// Reads every ref, with how far each branch is from its upstream.
    pub(super) fn refs_with_tracking(&self) -> Result<Refs> {
        let text = self.list_refs(&[refs::FORMAT])?;
        let mut refs = refs::parse(&text);
        let oids = oids(&text);
        let shape = self.history_shape(&oids);
        let known = {
            let tracked = self
                .tracked()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if tracked.shape == shape {
                tracked.counts.clone()
            } else {
                HashMap::new()
            }
        };

        let mut counts = HashMap::new();
        // Branches to count: their place in the list, and both commits.
        let mut missing: Vec<(usize, &str, Pair)> = Vec::new();
        for (index, upstream_ref) in &refs.upstreams {
            let branch = &mut refs.branches[*index];
            let Some(upstream) = &mut branch.upstream else {
                continue;
            };
            let Some(oid) = oids.get(upstream_ref.as_str()) else {
                upstream.gone = true;
                continue;
            };
            if *oid == branch.oid.as_str() {
                continue;
            }
            let pair = (branch.oid.clone(), Oid::new(*oid));
            if let Some(&(ahead, behind)) = known.get(&pair) {
                (upstream.ahead, upstream.behind) = (ahead, behind);
                counts.insert(pair, (ahead, behind));
            } else {
                missing.push((*index, upstream_ref, pair));
            }
        }

        if !missing.is_empty() {
            let names: Vec<String> = missing
                .iter()
                .map(|(index, ..)| format!("refs/heads/{}", refs.branches[*index].name))
                .collect();
            let counted = self.count_tracking(&names)?;
            // A branch that moved while Git counted was counted at another
            // commit. Show that, as the next refresh will, but don't keep it.
            let after = self.list_refs(&["--format=%(refname)%1f%(objectname)"])?;
            let after = self::oids(&after);
            let unchanged = self.history_shape(&after) == shape;
            for ((index, upstream_ref, pair), name) in missing.into_iter().zip(&names) {
                let Some(upstream) = &mut refs.branches[index].upstream else {
                    continue;
                };
                match counted.get(name) {
                    Some(Track::Gone) => upstream.gone = true,
                    Some(&Track::Counted(ahead, behind)) => {
                        (upstream.ahead, upstream.behind) = (ahead, behind);
                        if unchanged
                            && after.get(name.as_str()) == Some(&pair.0.as_str())
                            && after.get(upstream_ref) == Some(&pair.1.as_str())
                        {
                            counts.insert(pair, (ahead, behind));
                        }
                    }
                    None => {}
                }
            }
        }
        // Only what this snapshot used, so the map stays as small as the
        // list of branches.
        *self
            .tracked()
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Tracked { counts, shape };
        Ok(refs)
    }

    /// Has Git count these branches, several at once.
    fn count_tracking(&self, names: &[String]) -> Result<HashMap<String, Track>> {
        if names.len() > MOST_NAMES {
            return self.read_tracking(&["refs/heads/".to_owned()]);
        }
        let share = names.len().div_ceil(PROCESSES).max(FEWEST_A_PROCESS);
        thread::scope(|scope| {
            let reads: Vec<_> = names
                .chunks(share)
                .map(|names| scope.spawn(|| self.read_tracking(names)))
                .collect();
            let mut all = HashMap::with_capacity(names.len());
            for read in reads {
                all.extend(read.join().expect("tracking thread")?);
            }
            Ok(all)
        })
    }

    fn read_tracking(&self, patterns: &[String]) -> Result<HashMap<String, Track>> {
        let mut args = vec!["--format=%(refname)%1f%(upstream:track,nobracket)"];
        args.extend(patterns.iter().map(String::as_str));
        Ok(self
            .list_refs(&args)?
            .lines()
            .filter_map(|line| {
                let (name, track) = line.split_once('\u{1f}')?;
                Some((name.to_owned(), parse(track)))
            })
            .collect())
    }

    fn list_refs(&self, args: &[&str]) -> Result<String> {
        let args = ["for-each-ref"].iter().chain(args);
        let git = self.git();
        let output = git.run(&git.command(args).cwd(self.root()))?;
        Ok(output.stdout_lossy())
    }

    /// Where a shallow clone stops, and the commits `git replace` and
    /// grafts put in place of others: with these changed, the same two
    /// commits can be a different number of commits apart.
    fn history_shape(&self, oids: &HashMap<&str, &str>) -> String {
        let common = self.common_dir();
        let mut shape = String::new();
        for file in ["shallow", "info/grafts"] {
            shape.push_str(&std::fs::read_to_string(common.join(file)).unwrap_or_default());
            shape.push('\0');
        }
        let replaced: BTreeMap<_, _> = oids
            .iter()
            .filter(|(name, _)| name.starts_with("refs/replace/"))
            .collect();
        for (name, oid) in replaced {
            let _ = writeln!(shape, "{name} {oid}");
        }
        shape
    }
}

/// Each ref's object, from lines that start with its name and object ID.
fn oids(text: &str) -> HashMap<&str, &str> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            Some((fields.next()?, fields.next()?))
        })
        .collect()
}

fn parse(track: &str) -> Track {
    let count = |label: &str| {
        track
            .split(", ")
            .find_map(|part| part.strip_prefix(label)?.parse().ok())
            .unwrap_or(0)
    };
    if track == "gone" {
        Track::Gone
    } else {
        Track::Counted(count("ahead "), count("behind "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_git_says_of_an_upstream() {
        assert_eq!(parse("ahead 2, behind 3"), Track::Counted(2, 3));
        assert_eq!(parse("behind 3"), Track::Counted(0, 3));
        assert_eq!(parse(""), Track::Counted(0, 0));
        assert_eq!(parse("gone"), Track::Gone);
    }
}
