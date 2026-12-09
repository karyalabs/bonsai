//! Lines a diff removes in one place and adds, unchanged, in another: code
//! that moved rather than changed, as `git diff --color-moved` finds it.

use std::collections::HashMap;

use crate::patch::{Kind, LineSide, parse_hunks, parse_section, split_sections};

/// A run of moved lines in one file, on one side of the diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedLines {
    /// The path the diff lists the file under.
    pub path: String,
    /// `Old` where the lines moved from, `New` where they moved to.
    pub side: LineSide,
    /// The first and last line, 1-based, on `side`.
    pub start: usize,
    pub end: usize,
}

/// A block shorter than this many letters and digits isn't counted as
/// moved, so stray braces and blank lines that happen to repeat aren't
/// marked; Git uses the same bar.
const MIN_ALNUM: usize = 20;
/// Past this many changed lines on either side, nothing is marked: the
/// search would cost more than the marks are worth.
const MAX_CHANGED: usize = 20_000;

struct Changed<'a> {
    path: &'a str,
    line: usize,
    text: &'a str,
}

impl Changed<'_> {
    /// Whether `next` comes straight after this line in the same file.
    fn followed_by(&self, next: &Self) -> bool {
        self.path == next.path && self.line + 1 == next.line
    }
}

/// The moved lines of `patch`: each block of at least three removed lines
/// that's added again, in the same order and unchanged (in this file or
/// another), longest blocks first, each line counted once.
#[must_use]
pub fn moved_lines(patch: &str) -> Vec<MovedLines> {
    let sections: Vec<(String, &str)> = split_sections(patch)
        .into_iter()
        .filter_map(|section| {
            let (_, listed, body) = parse_section(section);
            Some((listed?, body?))
        })
        .collect();
    let mut removed: Vec<Changed<'_>> = Vec::new();
    let mut added: Vec<Changed<'_>> = Vec::new();
    for (path, body) in &sections {
        for hunk in parse_hunks(body).unwrap_or_default() {
            for line in hunk.lines {
                let text = line.text.trim_end_matches(['\n', '\r']);
                match line.kind {
                    Kind::Removed => removed.push(Changed {
                        path,
                        line: line.old,
                        text,
                    }),
                    Kind::Added => added.push(Changed {
                        path,
                        line: line.new,
                        text,
                    }),
                    Kind::Context | Kind::NoNewline => {}
                }
            }
            if removed.len() > MAX_CHANGED || added.len() > MAX_CHANGED {
                return Vec::new();
            }
        }
    }

    let mut by_text: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, line) in added.iter().enumerate() {
        by_text.entry(line.text).or_default().push(index);
    }
    let mut removed_moved = vec![false; removed.len()];
    let mut added_moved = vec![false; added.len()];
    let mut from = 0;
    while from < removed.len() {
        let candidates = by_text
            .get(removed[from].text)
            .map_or(&[][..], Vec::as_slice);
        // The longest run from here that some added block repeats.
        let mut best: Option<(usize, usize)> = None;
        for &to in candidates {
            if added_moved[to] {
                continue;
            }
            let mut length = 1;
            while from + length < removed.len()
                && to + length < added.len()
                && !added_moved[to + length]
                && removed[from + length - 1].followed_by(&removed[from + length])
                && added[to + length - 1].followed_by(&added[to + length])
                && removed[from + length].text == added[to + length].text
            {
                length += 1;
            }
            if best.is_none_or(|(_, longest)| length > longest) {
                best = Some((to, length));
            }
        }
        let Some((to, length)) = best else {
            from += 1;
            continue;
        };
        let alnum: usize = removed[from..from + length]
            .iter()
            .map(|line| line.text.chars().filter(|c| c.is_alphanumeric()).count())
            .sum();
        if length < 3 || alnum < MIN_ALNUM {
            from += 1;
            continue;
        }
        removed_moved[from..from + length].fill(true);
        added_moved[to..to + length].fill(true);
        from += length;
    }

    let mut moved = runs(&removed, &removed_moved, LineSide::Old);
    moved.extend(runs(&added, &added_moved, LineSide::New));
    moved
}

/// The marked lines of `lines` as runs of consecutive lines.
fn runs(lines: &[Changed<'_>], marked: &[bool], side: LineSide) -> Vec<MovedLines> {
    let mut runs: Vec<MovedLines> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !marked[index] {
            continue;
        }
        let continues = index > 0 && marked[index - 1] && lines[index - 1].followed_by(line);
        match runs.last_mut() {
            Some(run) if continues => run.end = line.line,
            _ => runs.push(MovedLines {
                path: line.path.to_owned(),
                side,
                start: line.line,
                end: line.line,
            }),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(path: &str, side: LineSide, start: usize, end: usize) -> MovedLines {
        MovedLines {
            path: path.into(),
            side,
            start,
            end,
        }
    }

    #[test]
    fn marks_a_block_moved_within_a_file() {
        let patch = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,6 +1,6 @@
-fn helper() {
-    compute_the_answer(42)
-}
 fn main() {
     run();
 }
+fn helper() {
+    compute_the_answer(42)
+}
";
        assert_eq!(
            moved_lines(patch),
            [
                run("a.rs", LineSide::Old, 1, 3),
                run("a.rs", LineSide::New, 4, 6)
            ]
        );
    }

    #[test]
    fn marks_a_block_moved_to_another_file_but_not_an_edit() {
        let patch = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,5 +1,1 @@
 use std::io;
-pub fn parse(text: &str) -> Value {
-    let tokens = tokenize(text);
-    build_tree(tokens)
-}
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1,2 +1,7 @@
 use std::fmt;
-let total = price * count;
+let total = price * count * tax;
+
+pub fn parse(text: &str) -> Value {
+    let tokens = tokenize(text);
+    build_tree(tokens)
+}
";
        assert_eq!(
            moved_lines(patch),
            [
                run("a.rs", LineSide::Old, 2, 5),
                run("b.rs", LineSide::New, 4, 7)
            ]
        );
    }

    #[test]
    fn skips_short_or_trivial_repeats() {
        // Braces and blank lines repeat everywhere; two lines are too few.
        let patch = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,6 +1,6 @@
-    }
-}
-
-let first_value = compute_something();
-let second_value = compute_other();
+let first_value = compute_something();
+let second_value = compute_other();
+
+    }
+}
+
";
        assert_eq!(moved_lines(patch), Vec::new());
    }

    #[test]
    fn splits_a_block_that_moved_in_two_pieces() {
        let patch = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,6 +1,7 @@
-alpha_line_number_one();
-alpha_line_number_two();
-alpha_line_number_three();
-omega_line_number_one();
-omega_line_number_two();
-omega_line_number_three();
+omega_line_number_one();
+omega_line_number_two();
+omega_line_number_three();
+between();
+alpha_line_number_one();
+alpha_line_number_two();
+alpha_line_number_three();
";
        assert_eq!(
            moved_lines(patch),
            [
                run("a.rs", LineSide::Old, 1, 6),
                run("a.rs", LineSide::New, 1, 3),
                run("a.rs", LineSide::New, 5, 7)
            ]
        );
    }
}
