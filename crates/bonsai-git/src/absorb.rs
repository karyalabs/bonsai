//! Absorb: folds staged changes into the unpushed commits that last touched
//! the lines they change, as `git absorb` does. Each change whose lines all
//! come from one of those commits becomes a `fixup!` of it; the rest stay
//! staged.

use std::collections::BTreeMap;

use crate::patch::header_path;
use crate::{Error, Integration, Oid, RebaseAction, Repository, Result, autosquash};

/// The most recent commits Absorb looks at.
const REACH: usize = 50;

/// Where Absorb would put the staged changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsorbPlan {
    /// The commits that take changes, oldest first, each with its summary
    /// and how many changes it takes.
    pub targets: Vec<AbsorbTarget>,
    /// Staged changes no single unpushed commit owns, which stay staged.
    pub left: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbsorbTarget {
    pub oid: Oid,
    pub summary: String,
    pub changes: usize,
}

/// One staged hunk, with no context lines, of a changed file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    path: String,
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
}

/// Reads the hunks of `git diff -U0` for files changed in place, skipping
/// added, deleted, renamed and binary files and submodules, which have no
/// lines to blame.
fn parse_hunks(diff: &str) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    let mut path: Option<String> = None;
    // Set for an added, deleted or binary file or a submodule, until the
    // next one.
    let mut skip = false;
    // Before a file's first hunk, where `+++` starts a header and not an
    // added line that starts with `++`.
    let mut header = true;
    for line in diff.lines() {
        if line.starts_with("@@ ") {
            header = false;
        }
        if line.starts_with("diff --git ") {
            path = None;
            skip = false;
            header = true;
        } else if line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("Binary files")
            || (line.starts_with("index ") && line.ends_with(" 160000"))
        {
            path = None;
            skip = true;
        } else if header && line.starts_with("+++ ") {
            path = header_path(line, "+++ ", "b/").filter(|_| !skip);
        } else if let (Some(path), Some(rest)) = (&path, line.strip_prefix("@@ -")) {
            let Some((ranges, _)) = rest.split_once(" @@") else {
                continue;
            };
            let Some((old, new)) = ranges.split_once(" +") else {
                continue;
            };
            let range = |text: &str| -> Option<(usize, usize)> {
                match text.split_once(',') {
                    Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
                    None => Some((text.parse().ok()?, 1)),
                }
            };
            let (Some((old_start, old_count)), Some((new_start, new_count))) =
                (range(old), range(new))
            else {
                continue;
            };
            hunks.push(Hunk {
                path: path.clone(),
                old_start,
                old_count,
                new_start,
                new_count,
            });
        }
    }
    hunks
}

/// A staged hunk and the unpushed commit that owns all its lines, if one
/// does.
type Owned = (Hunk, Option<Oid>);

/// `old` with `hunks` of it replaced by their lines in `new`. Hunks are of
/// one file and in order.
fn apply_hunks(old: &str, new: &str, hunks: &[&Hunk]) -> String {
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let mut out = String::with_capacity(new.len().max(old.len()));
    let mut next = 0;
    for hunk in hunks {
        // A hunk that removes nothing names the line it goes after.
        let start = if hunk.old_count == 0 {
            hunk.old_start
        } else {
            hunk.old_start - 1
        };
        for line in &old_lines[next.min(old_lines.len())..start.min(old_lines.len())] {
            out.push_str(line);
        }
        let from = if hunk.new_count == 0 {
            0
        } else {
            hunk.new_start - 1
        };
        for line in new_lines.iter().skip(from).take(hunk.new_count) {
            out.push_str(line);
        }
        next = start + hunk.old_count;
    }
    for line in old_lines.iter().skip(next) {
        out.push_str(line);
    }
    out
}

impl Repository {
    fn run_text(&self, args: &[&str]) -> Result<String> {
        Ok(self
            .git()
            .run(&self.git().command(args).cwd(self.root()))?
            .stdout_lossy())
    }

    /// A blob's text, or a refusal when it isn't UTF-8, which Absorb can't
    /// rebuild faithfully.
    fn blob_text(&self, spec: &str) -> Result<String> {
        let output = self.git().run(
            &self
                .git()
                .command(["cat-file", "blob", spec])
                .cwd(self.root()),
        )?;
        String::from_utf8(output.stdout).map_err(|_| {
            Error::Refused(format!(
                "{} isn't UTF-8 text, so Absorb leaves it alone. Unstage it and try again.",
                spec.split_once(':').map_or(spec, |(_, path)| path)
            ))
        })
    }

    /// The staged hunks and the commit each belongs to, if any, and the
    /// candidate commits' summaries.
    fn absorb_assignments(&self) -> Result<(Vec<Owned>, BTreeMap<String, String>)> {
        if self.run_text(&["diff", "--cached", "--quiet"]).is_ok() {
            return Err(Error::Refused(
                "Nothing is staged. Stage the changes to absorb first.".to_owned(),
            ));
        }
        // Unpushed commits on this branch, newest first.
        let reach = REACH.to_string();
        let log = self.run_text(&[
            "log",
            "-n",
            &reach,
            "--no-merges",
            "--format=%H%x1f%s",
            "HEAD",
            "--not",
            "--remotes",
        ])?;
        let candidates: BTreeMap<String, String> = log
            .lines()
            .filter_map(|line| line.split_once('\u{1f}'))
            .map(|(oid, summary)| (oid.to_owned(), summary.to_owned()))
            .collect();
        let diff = self.run_text(&[
            "diff",
            "--cached",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            // Line numbers of the stored bytes, which get rewritten, not
            // of a text converter's output.
            "--no-textconv",
            "--no-renames",
            // A submodule as one `Subproject commit` change, which
            // `parse_hunks` skips, not the diff of its files that
            // `diff.submodule=diff` asks for.
            "--submodule=short",
            // `parse_hunks` reads `+++ b/`, whatever `diff.noprefix` says.
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ])?;
        let mut assigned = Vec::new();
        for hunk in parse_hunks(&diff) {
            let owner = if hunk.old_count == 0 || candidates.is_empty() {
                None
            } else {
                let range = format!("{},+{}", hunk.old_start, hunk.old_count);
                let blame = self.run_text(&[
                    "blame",
                    "--porcelain",
                    "--no-textconv",
                    "-L",
                    &range,
                    "HEAD",
                    "--",
                    &hunk.path,
                ])?;
                let mut owners = blame
                    .lines()
                    .filter_map(|line| {
                        let oid = line.split(' ').next()?;
                        (oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
                            .then_some(oid)
                    })
                    .collect::<Vec<_>>();
                owners.dedup();
                match owners.as_slice() {
                    [one] if candidates.contains_key(*one) => Some(Oid::new(*one)),
                    _ => None,
                }
            };
            assigned.push((hunk, owner));
        }
        Ok((assigned, candidates))
    }

    /// Where Absorb would put the staged changes, without changing anything.
    ///
    /// # Errors
    /// When nothing is staged or Git fails.
    pub fn absorb_plan(&self) -> Result<AbsorbPlan> {
        let (assigned, candidates) = self.absorb_assignments()?;
        let order = self.run_text(&["rev-list", "--reverse", "-n", &REACH.to_string(), "HEAD"])?;
        let mut plan = AbsorbPlan::default();
        for oid in order.lines() {
            let changes = assigned
                .iter()
                .filter(|(_, owner)| owner.as_ref().is_some_and(|o| o.as_str() == oid))
                .count();
            if changes > 0 {
                plan.targets.push(AbsorbTarget {
                    oid: Oid::new(oid),
                    summary: candidates.get(oid).cloned().unwrap_or_default(),
                    changes,
                });
            }
        }
        plan.left = assigned.iter().filter(|(_, owner)| owner.is_none()).count();
        Ok(plan)
    }

    /// Commits each staged change that one unpushed commit owns as a
    /// `fixup!` of that commit, leaving the rest staged. With `squash`, an
    /// interactive rebase then folds the fixups in. A stop with conflicts
    /// leaves the rebase in progress.
    ///
    /// # Errors
    /// When nothing is staged, no change has an owner, or Git fails.
    pub fn absorb(&self, squash: bool) -> Result<(AbsorbPlan, Integration)> {
        let plan = self.absorb_plan()?;
        if plan.targets.is_empty() {
            return Err(Error::Refused(
                "None of the staged changes edit lines from a single unpushed commit, so they stay staged."
                    .to_owned(),
            ));
        }
        let (assigned, _) = self.absorb_assignments()?;
        let staged_tree = self.run_text(&["write-tree"])?.trim().to_owned();
        let head = self.run_text(&["rev-parse", "HEAD"])?.trim().to_owned();
        let undo = |error: Error| {
            // Put the branch and the staged changes back as they were.
            let _ = self.run_text(&["reset", "-q", "--soft", &head]);
            let _ = self.run_text(&["read-tree", &staged_tree]);
            error
        };
        // Each file's content at HEAD and staged, with its mode.
        let mut files: BTreeMap<String, (String, String, String)> = BTreeMap::new();
        for (hunk, owner) in &assigned {
            if owner.is_none() || files.contains_key(&hunk.path) {
                continue;
            }
            let old = self.blob_text(&format!("HEAD:{}", hunk.path))?;
            let new = self.blob_text(&format!(":{}", hunk.path))?;
            let entry = self.run_text(&["ls-files", "-s", "--", &hunk.path])?;
            let mode = entry.split(' ').next().unwrap_or("100644").to_owned();
            files.insert(hunk.path.clone(), (old, new, mode));
        }
        let mut done: Vec<&Hunk> = Vec::new();
        for target in &plan.targets {
            let mine: Vec<&Hunk> = assigned
                .iter()
                .filter(|(_, owner)| owner.as_ref() == Some(&target.oid))
                .map(|(hunk, _)| hunk)
                .collect();
            done.extend(mine.iter().copied());
            done.sort_by_key(|h| (h.path.clone(), h.old_start));
            self.run_text(&["read-tree", "HEAD"]).map_err(undo)?;
            let paths: Vec<&String> = mine.iter().map(|h| &h.path).collect();
            for (path, (old, new, mode)) in &files {
                if !paths.contains(&path) {
                    continue;
                }
                let hunks: Vec<&Hunk> = done.iter().copied().filter(|h| &h.path == path).collect();
                let content = apply_hunks(old, new, &hunks);
                let blob = self
                    .git()
                    .run(
                        &self
                            .git()
                            .command(["hash-object", "-w", "--no-filters", "--stdin"])
                            .cwd(self.root())
                            .stdin(content.into_bytes()),
                    )
                    .map_err(undo)?
                    .stdout_lossy()
                    .trim()
                    .to_owned();
                self.run_text(&[
                    "update-index",
                    "--cacheinfo",
                    &format!("{mode},{blob},{path}"),
                ])
                .map_err(undo)?;
            }
            self.git()
                .run(
                    &self
                        .git()
                        .command([
                            "commit",
                            "-q",
                            "--no-verify",
                            &format!("--fixup={}", target.oid),
                        ])
                        .cwd(self.root())
                        .env("GIT_EDITOR", "true"),
                )
                .map_err(undo)?;
        }
        self.run_text(&["read-tree", &staged_tree])?;
        if !squash {
            return Ok((plan, Integration::Completed));
        }
        let oldest = &plan.targets[0].oid;
        let base = self
            .run_text(&["rev-parse", "--verify", "-q", &format!("{oldest}^")])
            .ok()
            .map(|text| text.trim().to_owned());
        let mut steps = self.rebase_steps(base.as_deref())?;
        autosquash(&mut steps);
        if !steps.iter().any(|s| s.action == RebaseAction::Fixup) {
            return Ok((plan, Integration::Completed));
        }
        let result = self.rebase_interactive(base.as_deref(), &steps)?;
        if result == Integration::Completed {
            // The rebase's autostash brings back what stayed staged as
            // unstaged; the tree it ends on is the same, so stage it again.
            self.run_text(&["read-tree", &staged_tree])?;
        }
        Ok((plan, result))
    }
}

#[cfg(test)]
mod tests {
    use super::{Hunk, apply_hunks, parse_hunks};

    #[test]
    fn reads_zero_context_hunks_of_changed_files() {
        let diff = "\
diff --git a/a.txt b/a.txt
index 1..2 100644
--- a/a.txt
+++ b/a.txt
@@ -2 +2 @@ x
-b
+B
@@ -5,0 +6,2 @@ y
+n1
+n2
diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+hello
";
        assert_eq!(
            parse_hunks(diff),
            vec![
                Hunk {
                    path: "a.txt".into(),
                    old_start: 2,
                    old_count: 1,
                    new_start: 2,
                    new_count: 1
                },
                Hunk {
                    path: "a.txt".into(),
                    old_start: 5,
                    old_count: 0,
                    new_start: 6,
                    new_count: 2
                },
            ]
        );
    }

    #[test]
    fn reads_quoted_names_and_skips_submodules() {
        let diff = "\
diff --git a/sp ace.txt b/sp ace.txt
index 1..2 100644
--- a/sp ace.txt\t
+++ b/sp ace.txt\t
@@ -1 +1 @@
-a
+++ not a header
diff --git \"a/qu\\\"ote.txt\" \"b/qu\\\"ote.txt\"
index 1..2 100644
--- \"a/qu\\\"ote.txt\"
+++ \"b/qu\\\"ote.txt\"
@@ -2 +2 @@
-b
+B
diff --git a/sub b/sub
index 1..2 160000
--- a/sub
+++ b/sub
@@ -1 +1 @@
-Subproject commit 1
+Subproject commit 2
";
        let paths: Vec<_> = parse_hunks(diff).into_iter().map(|h| h.path).collect();
        assert_eq!(paths, ["sp ace.txt", "qu\"ote.txt"]);
    }

    #[test]
    fn applies_some_hunks_of_a_file() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB\nc\nd\ne\nn1\nn2\n";
        let hunks = parse_hunks("+++ b/f\n@@ -2 +2 @@\n-b\n+B\n@@ -5,0 +6,2 @@\n+n1\n+n2\n");
        assert_eq!(apply_hunks(old, new, &[&hunks[0]]), "a\nB\nc\nd\ne\n");
        assert_eq!(
            apply_hunks(old, new, &[&hunks[1]]),
            "a\nb\nc\nd\ne\nn1\nn2\n"
        );
        assert_eq!(apply_hunks(old, new, &[&hunks[0], &hunks[1]]), new);
    }
}
