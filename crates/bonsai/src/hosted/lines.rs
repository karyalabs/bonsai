//! Reading a file's diff: the line numbers of its lines, the range of
//! lines a comment covers and how it is named, the facts worked out once
//! for each file, and suggested changes in line comments.

use bonsai_providers::{ChangedFile, LineComment, LineTarget};

use crate::review_progress::ReviewProgress;

/// A diff line's text without its leading `+`, `-` or space, which the
/// row's bar shows instead. A `\ No newline at end of file` note has no
/// such mark, so it stays whole.
#[must_use]
pub fn line_text(line: &str) -> &str {
    if line.starts_with('\\') {
        return line;
    }
    line.get(1..).unwrap_or_default()
}

/// Each line of a unified diff's hunks with its old and new line number:
/// `None` on the side a line isn't on, and for `@@` headers.
#[must_use]
pub fn line_numbers(patch: &str) -> Vec<(Option<u32>, Option<u32>)> {
    line_numbers_iter(patch).collect()
}

/// [`line_numbers`] a line at a time, so a caller can stop early.
pub(super) fn line_numbers_iter(
    patch: &str,
) -> impl Iterator<Item = (Option<u32>, Option<u32>)> + '_ {
    let (mut old, mut new) = (0u32, 0u32);
    patch.lines().map(move |line| {
        if let Some(header) = line.strip_prefix("@@ ") {
            // @@ -12,3 +14,5 @@
            let mut parts = header.split_whitespace();
            let start = |part: Option<&str>, sign: char| {
                part.and_then(|p| p.strip_prefix(sign))
                    .and_then(|p| p.split(',').next())
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(1)
            };
            old = start(parts.next(), '-');
            new = start(parts.next(), '+');
            (None, None)
        } else if line.starts_with('+') {
            new += 1;
            (None, Some(new - 1))
        } else if line.starts_with('-') {
            old += 1;
            (Some(old - 1), None)
        } else if line.starts_with('\\') {
            // "\ No newline at end of file"
            (None, None)
        } else {
            old += 1;
            new += 1;
            (Some(old - 1), Some(new - 1))
        }
    })
}

/// How many lines of a file's diff one row of the detail pane holds. The
/// pane builds only the rows on screen, so this bounds what a frame of a
/// long diff costs.
pub(super) const FILE_CHUNK: usize = 40;

/// Which of a file's `parts` rows of the detail pane holds row `row` of
/// its diff, or what shows under the whole diff for `None`: the last
/// part draws whatever is left.
pub(super) fn part_of(row: Option<usize>, parts: usize) -> usize {
    let last = parts.saturating_sub(1);
    row.map_or(last, |row| (row / FILE_CHUNK).min(last))
}

/// The comment target for rows `anchor` to `head` of a file's diff, in
/// either order, and the first and last rows it covers. The rows stay in
/// the anchor's hunk, and lines that aren't in the file (`@@` headers)
/// are left off the ends. `None` when no row there is a line.
#[must_use]
pub fn range_target(
    file: &ChangedFile,
    anchor: usize,
    head: usize,
) -> Option<((usize, usize), LineTarget)> {
    FileFacts::new(file).range_target(file, anchor, head)
}

/// Where the lines of a hunk start on each side, from its header:
/// `@@ -12,3 +14,5 @@` is `(12, 14)`.
fn hunk_starts(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.strip_prefix("@@ ")?.split_whitespace();
    let start = |part: Option<&str>, sign: char| {
        part.and_then(|p| p.strip_prefix(sign))
            .and_then(|p| p.split(',').next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(1)
    };
    let old = start(parts.next(), '-');
    Some((old, start(parts.next(), '+')))
}

/// Where each row of a diff sits on both sides, as `(old, new)`: an added
/// line counts as the old line after it, and a removed line as the new
/// line after it (`RangeStart::start_position`). The whole diff is
/// walked: [`FileFacts::position`] finds one row's without that, and
/// this says what it must find.
#[cfg(test)]
fn diff_positions(patch: &str) -> Vec<(u32, u32)> {
    let (mut old, mut new) = (0u32, 0u32);
    patch
        .lines()
        .map(|line| {
            let at = (old, new);
            if let Some(header) = line.strip_prefix("@@ ") {
                let mut parts = header.split_whitespace();
                let start = |part: Option<&str>, sign: char| {
                    part.and_then(|p| p.strip_prefix(sign))
                        .and_then(|p| p.split(',').next())
                        .and_then(|n| n.parse::<u32>().ok())
                        .unwrap_or(1)
                };
                old = start(parts.next(), '-');
                new = start(parts.next(), '+');
                return (0, 0);
            }
            if line.starts_with('+') {
                new += 1;
            } else if line.starts_with('-') {
                old += 1;
            } else if !line.starts_with('\\') {
                old += 1;
                new += 1;
            }
            at
        })
        .collect()
}

/// One line as words: `line 12`, or `old line 4` for a removed one.
fn line_label(old: Option<u32>, new: Option<u32>) -> Option<String> {
    match (new, old) {
        (Some(n), _) => Some(format!("line {n}")),
        (None, Some(n)) => Some(format!("old line {n}")),
        (None, None) => None,
    }
}

/// The lines a comment covers, from `start` (when it has several) to
/// `end`, each as `(old, new)`: `line 12`, `lines 12–18`, `old lines 3–5`,
/// or `old line 11 to line 12` across sides.
fn lines_text(
    start: Option<(Option<u32>, Option<u32>)>,
    (old, new): (Option<u32>, Option<u32>),
) -> String {
    let Some(end) = line_label(old, new) else {
        return "outdated".to_owned();
    };
    let Some((start_old, start_new)) = start.filter(|s| *s != (old, new)) else {
        return end;
    };
    match ((start_new, start_old), (new, old)) {
        ((Some(a), _), (Some(b), _)) => format!("lines {a}–{b}"),
        ((None, Some(a)), (None, Some(b))) => format!("old lines {a}–{b}"),
        _ => match line_label(start_old, start_new) {
            Some(first) => format!("{first} to {end}"),
            None => end,
        },
    }
}

/// The lines a new comment is on, as [`lines_text`] puts them.
pub(super) fn target_lines_text(target: &LineTarget) -> String {
    lines_text(
        target.start.map(|s| (s.old_line, s.new_line)),
        (target.old_line, target.new_line),
    )
}

/// The lines a line comment is on, as [`lines_text`] puts them.
pub(super) fn comment_lines_text(comment: &LineComment) -> String {
    let start = match (comment.start_line, comment.old_start_line) {
        (Some(n), _) => Some((None, Some(n))),
        (None, Some(n)) => Some((Some(n), None)),
        (None, None) => None,
    };
    lines_text(start, (comment.old_line, comment.line))
}

/// Where a held-back line comment stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DraftState {
    /// On the head commit: a review sends it.
    Pending,
    /// Written on an older commit, and not on a line of the head's.
    Older,
    /// It followed its line through a push, among lines that changed:
    /// not sent before its line is confirmed.
    Moved,
}

impl DraftState {
    /// What its badge says.
    pub(super) fn badge(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Older => "Older commit",
            Self::Moved => "Moved, check its line",
        }
    }
}

/// What a held-back line comment's card says beside its badge.
pub(super) fn draft_note(target: &LineTarget, state: DraftState) -> String {
    let note = match state {
        DraftState::Older => "Written on an older commit · Not sent",
        DraftState::Moved => "Not sent until you keep it here or move it",
        DraftState::Pending => "Sent with your review",
    };
    match target.start {
        Some(_) => format!("{} · {note}", capitalize(&target_lines_text(target))),
        None => note.to_owned(),
    }
}

/// `text` with its first letter in capitals, for the start of a label.
pub(super) fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// What the Files tab needs of a changed file that would otherwise be
/// worked out again on every frame, from its whole diff: worked out once
/// when the files load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileFacts {
    /// The file's viewed mark: see [`ReviewProgress::mark`].
    pub(super) mark: String,
    /// Lines in its diff.
    pub(super) lines: usize,
    /// The old and new line numbers of each line of its diff.
    pub(super) numbers: Vec<(Option<u32>, Option<u32>)>,
    /// Where each line of its diff starts in the patch, and where one
    /// after the last would, so the rows of one part are read without
    /// walking the diff from its start.
    starts: Vec<u32>,
    /// The first row that shows each line of the new file (kept or
    /// added), by line, and each removed line of the old one: where a
    /// comment on that line goes, found without walking the diff.
    new_rows: Vec<(u32, u32)>,
    old_rows: Vec<(u32, u32)>,
}

impl FileFacts {
    pub(super) fn new(file: &ChangedFile) -> Self {
        let patch = file.patch.as_deref().unwrap_or_default();
        let numbers: Vec<_> = line_numbers_iter(patch).collect();
        let mut starts = Vec::with_capacity(numbers.len());
        let (mut new_rows, mut old_rows) = (Vec::new(), Vec::new());
        let mut at = 0usize;
        for (row, (line, &(old, new))) in patch.split('\n').zip(&numbers).enumerate() {
            starts.push(u32::try_from(at).unwrap_or(u32::MAX));
            at += line.len() + 1;
            if line.starts_with("@@") {
                continue;
            }
            let row = u32::try_from(row).unwrap_or(u32::MAX);
            match (line.starts_with('-'), old, new) {
                (false, _, Some(new)) => new_rows.push((new, row)),
                (true, Some(old), _) => old_rows.push((old, row)),
                _ => {}
            }
        }
        // Where a line after the last would start: the last one's end.
        starts.push(u32::try_from(at).unwrap_or(u32::MAX));
        // The first row of each line: sorting keeps rows in their order.
        for rows in [&mut new_rows, &mut old_rows] {
            rows.sort_by_key(|(line, _)| *line);
            rows.dedup_by_key(|(line, _)| *line);
        }
        Self {
            mark: ReviewProgress::mark(file),
            lines: numbers.len(),
            numbers,
            starts,
            new_rows,
            old_rows,
        }
    }

    /// Rows `rows` of `patch`, the diff these facts are of: each with
    /// its row, its text and its line numbers. Only those rows are read.
    pub(super) fn rows<'a>(
        &'a self,
        patch: &'a str,
        rows: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (usize, &'a str, (Option<u32>, Option<u32>))> + 'a {
        let end = rows.end.min(self.numbers.len());
        (rows.start.min(end)..end).map(move |row| {
            let from = self.starts[row] as usize;
            // Up to the line break before the next line.
            let to = (self.starts[row + 1] as usize - 1).min(patch.len());
            // A diff these aren't the facts of has no such line.
            let line = patch.get(from..to.max(from)).unwrap_or_default();
            (
                row,
                line.strip_suffix('\r').unwrap_or(line),
                self.numbers[row],
            )
        })
    }

    /// Whether these may be the facts of `patch`: they end where it
    /// does.
    pub(super) fn is_of(&self, patch: &str) -> bool {
        self.starts
            .last()
            .is_some_and(|end| *end as usize == patch.len() + 1)
    }

    /// Whether row `row` of `patch` starts a hunk.
    fn starts_hunk(&self, patch: &str, row: usize) -> bool {
        self.rows(patch, row..row + 1)
            .next()
            .is_some_and(|(_, line, _)| line.starts_with("@@"))
    }

    /// Where row `row` of `patch` sits on both sides, as `(old, new)`:
    /// an added line counts as the old line after it, and a removed
    /// line as the new line after it (`RangeStart::start_position`).
    /// Found from the numbers of the rows before it in its hunk, not by
    /// walking the diff from its start.
    fn position(&self, patch: &str, row: usize) -> (u32, u32) {
        let Some(&(old, new)) = self.numbers.get(row) else {
            return (0, 0);
        };
        // The side a row has no number on continues from the last row
        // that had one, or from where the hunk starts.
        let before = |old_side: bool| {
            for earlier in (0..row).rev() {
                let (old, new) = self.numbers[earlier];
                if let Some(line) = if old_side { old } else { new } {
                    return line + 1;
                }
                let starts = self
                    .rows(patch, earlier..earlier + 1)
                    .next()
                    .and_then(|(_, line, _)| hunk_starts(line));
                if let Some((old, new)) = starts {
                    return if old_side { old } else { new };
                }
            }
            0
        };
        (
            old.unwrap_or_else(|| before(true)),
            new.unwrap_or_else(|| before(false)),
        )
    }

    /// The comment target for rows `anchor` to `head` of `file`'s diff,
    /// which these are the facts of: see [`range_target`]. Only the rows
    /// between the two are looked at, and each line's numbers are the
    /// ones already worked out, so picking lines far down a long diff
    /// costs no walk of it.
    pub(super) fn range_target(
        &self,
        file: &ChangedFile,
        anchor: usize,
        head: usize,
    ) -> Option<((usize, usize), LineTarget)> {
        let patch = file.patch.as_deref()?;
        let last_row = self.numbers.len().checked_sub(1)?;
        let anchor = anchor.min(last_row);
        let head = head.min(last_row);
        // Up to the edge of the anchor's hunk: a hunk goes from its
        // header to the row before the next.
        let head = if head >= anchor {
            (anchor + 1..=head)
                .find(|row| self.starts_hunk(patch, *row))
                .map_or(head, |next| next - 1)
        } else {
            (head + 1..=anchor)
                .rev()
                .find(|row| self.starts_hunk(patch, *row))
                .unwrap_or(head)
        };
        let (low, high) = (anchor.min(head), anchor.max(head));
        let is_line = |r: &usize| self.numbers[*r] != (None, None);
        let first = (low..=high).find(is_line)?;
        let last = (low..=high).rev().find(is_line)?;
        let (old_line, new_line) = self.numbers[last];
        let start = (first != last).then(|| {
            let (old, new) = self.numbers[first];
            bonsai_providers::RangeStart {
                old_line: old,
                new_line: new,
                start_position: self.position(patch, first),
                end_position: self.position(patch, last),
            }
        });
        Some((
            (first, last),
            LineTarget {
                path: file.path.clone(),
                old_path: file.old_path.clone(),
                old_line,
                new_line,
                start,
            },
        ))
    }

    /// The row of the diff `comment` shows under: the first that is its
    /// line, on its side. `None` for a comment on a line the diff
    /// doesn't hold, which shows under it.
    pub(super) fn comment_row(&self, comment: &LineComment) -> Option<usize> {
        let (rows, line) = match (comment.line, comment.old_line) {
            (Some(line), _) => (&self.new_rows, line),
            (None, Some(line)) => (&self.old_rows, line),
            (None, None) => return None,
        };
        let at = rows.binary_search_by_key(&line, |(line, _)| *line).ok()?;
        Some(rows[at].1 as usize)
    }

    /// [`Self::comment_row`] of each of `comments`.
    pub(super) fn comment_rows(&self, comments: &[&LineComment]) -> Vec<Option<usize>> {
        comments
            .iter()
            .map(|comment| self.comment_row(comment))
            .collect()
    }
}

/// A comment's text around its ```` ```suggestion ```` block, and the
/// suggested code: `None` when it has none.
pub(super) fn split_suggestion(body: &str) -> Option<(String, String, String)> {
    let lines: Vec<&str> = body.lines().collect();
    let open = lines
        .iter()
        .position(|l| l.trim_start().starts_with("```suggestion"))?;
    let close = open
        + 1
        + lines[open + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with("```"))?;
    Some((
        lines[..open].join("\n").trim().to_owned(),
        lines[open + 1..close].join("\n"),
        lines[close + 1..].join("\n").trim().to_owned(),
    ))
}

/// A change a reviewer suggested in a line comment: lines `start` to `end`
/// of `path` become `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestedChange {
    pub path: String,
    pub start: u32,
    pub end: u32,
    pub text: String,
}

/// The change a line comment suggests, from its ```` ```suggestion ````
/// block. GitHub marks the lines with the comment's range; GitLab's
/// ```` ```suggestion:-1+2 ```` reaches lines above and below the
/// comment's.
pub(super) fn suggested_change(comment: &LineComment) -> Option<SuggestedChange> {
    let line = comment.line?;
    let mut lines = comment.comment.body.lines();
    let fence = lines.find(|l| l.trim_start().starts_with("```suggestion"))?;
    let spec = fence.trim().trim_start_matches("```suggestion");
    // GitLab's offsets count from the comment's last line, whatever lines
    // the comment covers; GitHub's block replaces the comment's lines.
    let (start, below) = match spec.strip_prefix(':') {
        Some(range) => {
            let range = range.trim().strip_prefix('-')?;
            let (above, below) = range.split_once('+')?;
            (
                line.checked_sub(above.parse::<u32>().ok()?)?,
                below.parse::<u32>().ok()?,
            )
        }
        // A range that starts on a removed line has no lines of the new
        // file to replace from: GitHub offers no change to apply there.
        None if spec.trim().is_empty() && comment.old_start_line.is_some() => return None,
        None if spec.trim().is_empty() => (comment.start_line.unwrap_or(line).min(line), 0),
        None => return None,
    };
    let mut text = Vec::new();
    let mut closed = false;
    for l in lines {
        if l.trim_start().starts_with("```") {
            closed = true;
            break;
        }
        text.push(l);
    }
    if !closed {
        return None;
    }
    if start == 0 {
        return None;
    }
    Some(SuggestedChange {
        path: comment.path.clone(),
        start,
        end: line + below,
        text: text.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{Comment, FileChange, Person};

    use super::*;

    #[test]
    fn places_each_comment_once_whichever_part_draws_it() {
        use std::fmt::Write as _;
        // 100 rows: the header, 59 added lines, a second hunk's header,
        // then a line removed, one kept and 37 added.
        let mut patch = "@@ -1,0 +1,59 @@".to_owned();
        for n in 1..60 {
            let _ = write!(patch, "\n+line {n}");
        }
        patch.push_str("\n@@ -70,2 +80,38 @@\n-gone\n kept");
        for n in 0..37 {
            let _ = write!(patch, "\n+more {n}");
        }
        let facts = FileFacts::new(&changed_file("a.rs", Some(patch.clone())));
        assert_eq!(facts.numbers.len(), 100);
        let on = |line: Option<u32>, old_line: Option<u32>| LineComment {
            path: "a.rs".into(),
            line,
            old_line,
            start_line: None,
            old_start_line: None,
            comment: Comment {
                id: "1".into(),
                author: Person::default(),
                body: String::new(),
                created_at: String::new(),
                reactions: Vec::new(),
            },
            thread: "1".into(),
            resolved: false,
        };
        let comments = [
            // The last line of the first part, the first of the second.
            on(Some(39), None),
            on(Some(40), None),
            // A reply on the same line shows with it.
            on(Some(40), None),
            // The removed line 70, and the kept line, which is old 71
            // and new 80: a comment on new 80 isn't put on old 70.
            on(None, Some(70)),
            on(Some(80), None),
            // A comment on several lines shows under its last.
            LineComment {
                start_line: Some(38),
                ..on(Some(81), None)
            },
            // Lines the diff doesn't hold, and no line at all.
            on(Some(500), None),
            on(None, Some(71)),
            on(None, None),
        ];
        let comments: Vec<&LineComment> = comments.iter().collect();
        let rows = facts.comment_rows(&comments);
        assert_eq!(
            rows,
            [
                Some(39),
                Some(40),
                Some(40),
                Some(61),
                Some(62),
                Some(63),
                None,
                None,
                None
            ]
        );
        let parts: Vec<usize> = rows.iter().map(|row| part_of(*row, 3)).collect();
        assert_eq!(parts, [0, 1, 1, 1, 1, 1, 2, 2, 2]);
        // A file drawn as one part (viewed, or short) holds them all.
        assert_eq!(part_of(Some(90), 1), 0);
        assert_eq!(part_of(None, 0), 0);
        assert_eq!(facts.comment_rows(&[]), []);
        // Each row is read by where it starts, whichever rows are asked
        // for, and none past the end.
        let lines: Vec<&str> = patch.lines().collect();
        for range in [0..40, 40..80, 80..usize::MAX, 99..100, 100..140] {
            let read: Vec<(usize, &str)> = facts
                .rows(&patch, range.clone())
                .map(|(row, line, numbers)| {
                    assert_eq!(numbers, facts.numbers[row]);
                    (row, line)
                })
                .collect();
            let end = range.end.min(100);
            let start = range.start.min(end);
            let wanted: Vec<(usize, &str)> = (start..end).map(|row| (row, lines[row])).collect();
            assert_eq!(read, wanted, "{range:?}");
        }
    }

    #[test]
    fn keeps_a_no_newline_note_whole() {
        assert_eq!(line_text("+new"), "new");
        assert_eq!(line_text(" keep"), "keep");
        assert_eq!(line_text("-"), "");
        assert_eq!(line_text(""), "");
        assert_eq!(
            line_text("\\ No newline at end of file"),
            "\\ No newline at end of file"
        );
    }

    #[test]
    fn numbers_diff_lines() {
        let patch = "@@ -10,3 +10,4 @@ fn x\n keep\n-old\n+new\n+more\n keep2\n\\ No newline at end of file";
        assert_eq!(
            line_numbers(patch),
            [
                (None, None),
                (Some(10), Some(10)),
                (Some(11), None),
                (None, Some(11)),
                (None, Some(12)),
                (Some(12), Some(13)),
                (None, None),
            ]
        );
    }

    /// Picking lines used to walk the whole diff three times over; a
    /// file's facts now answer from the rows picked. What they say is
    /// what the walk said, for every row and every pair of rows.
    #[test]
    fn facts_place_a_range_as_a_walk_of_the_diff_does() {
        let patch = "@@ -3,6 +3,7 @@ fn main() {\n context\n-old a\n-old b\n+new a\n+new b\n+new c\n context\n\\ No newline at end of file\n@@ -40,3 +41,2 @@\n+added first\n kept\n-gone\n-gone too\n@@ -90 +80,2 @@\n-last\n+last\n+and more";
        let file = changed_file("a.rs", Some(patch.to_owned()));
        let facts = FileFacts::new(&file);
        let positions = diff_positions(patch);
        let rows = patch.lines().count();
        for (row, (line, position)) in patch.lines().zip(&positions).enumerate() {
            // A header's own place is never asked for.
            if !line.starts_with("@@") {
                assert_eq!(facts.position(patch, row), *position, "row {row}");
            }
        }
        // The walk, as it was: each row's hunk, numbers and place.
        let walked = |anchor: usize, head: usize| {
            let mut hunks = Vec::new();
            let mut hunk = 0usize;
            for line in patch.lines() {
                hunk += usize::from(line.starts_with("@@"));
                hunks.push(hunk);
            }
            let numbers = line_numbers(patch);
            let anchor = anchor.min(hunks.len() - 1);
            let head = head.min(hunks.len() - 1);
            let head = if head >= anchor {
                (anchor..=head)
                    .take_while(|r| hunks[*r] == hunks[anchor])
                    .last()?
            } else {
                (head..=anchor)
                    .rev()
                    .take_while(|r| hunks[*r] == hunks[anchor])
                    .last()?
            };
            let (low, high) = (anchor.min(head), anchor.max(head));
            let is_line = |r: &usize| numbers[*r] != (None, None);
            let first = (low..=high).find(is_line)?;
            let last = (low..=high).rev().find(is_line)?;
            Some((
                (first, last),
                numbers[last],
                (first != last).then(|| (numbers[first], positions[first], positions[last])),
            ))
        };
        for anchor in 0..rows + 2 {
            for head in 0..rows + 2 {
                let got = facts
                    .range_target(&file, anchor, head)
                    .map(|(rows, target)| {
                        (
                            rows,
                            (target.old_line, target.new_line),
                            target.start.map(|start| {
                                (
                                    (start.old_line, start.new_line),
                                    start.start_position,
                                    start.end_position,
                                )
                            }),
                        )
                    });
                assert_eq!(got, walked(anchor, head), "{anchor} to {head}");
            }
        }
    }

    /// Before, a file's facts and the lines a comment could go on
    /// stopped at 400 rows of its diff.
    #[test]
    fn a_long_diff_has_every_line() {
        use std::fmt::Write as _;
        let mut patch = "@@ -0,0 +1,1000 @@".to_owned();
        for n in 1..=1000 {
            let _ = write!(patch, "\n+line {n}");
        }
        let file = changed_file("big.rs", Some(patch));
        let facts = FileFacts::new(&file);
        assert_eq!(facts.numbers.len(), 1001);
        let ((first, last), target) = range_target(&file, 900, 900).unwrap();
        assert_eq!((first, last), (900, 900));
        assert_eq!(target.new_line, Some(900));
        // A range near the end, dragged upwards.
        let ((first, last), target) = range_target(&file, 1000, 990).unwrap();
        assert_eq!((first, last), (990, 1000));
        assert_eq!(target.new_line, Some(1000));
        assert_eq!(target.start.unwrap().new_line, Some(990));
    }

    fn line_comment(body: &str, line: u32, start_line: Option<u32>) -> LineComment {
        LineComment {
            path: "src/lib.rs".into(),
            line: Some(line),
            old_line: None,
            start_line,
            old_start_line: None,
            comment: Comment {
                id: String::new(),
                author: Person::default(),
                body: body.into(),
                created_at: String::new(),
                reactions: Vec::new(),
            },
            thread: "1".into(),
            resolved: false,
        }
    }

    #[test]
    fn reads_suggested_changes() {
        let github = line_comment(
            "Shorter:\n```suggestion\nlet a = 1;\nlet b = 2;\n```\nThanks",
            12,
            Some(10),
        );
        assert_eq!(
            suggested_change(&github),
            Some(SuggestedChange {
                path: "src/lib.rs".into(),
                start: 10,
                end: 12,
                text: "let a = 1;\nlet b = 2;".into(),
            })
        );
        let gitlab = line_comment("```suggestion:-1+2\nx\n```", 5, None);
        let change = suggested_change(&gitlab).unwrap();
        assert_eq!((change.start, change.end), (4, 7));
        // Deleting the line.
        let delete = line_comment("```suggestion\n```", 3, None);
        assert_eq!(suggested_change(&delete).unwrap().text, "");
        for body in [
            "No code here",
            "```suggestion\nnever closed",
            "```rust\nx\n```",
        ] {
            assert_eq!(suggested_change(&line_comment(body, 3, None)), None);
        }
    }

    /// `ReviewProgress::mark` as it was first written: saved marks must keep
    /// matching.
    #[test]
    fn reads_a_suggestion_on_a_range_of_lines() {
        // GitHub: the block replaces the comment's lines.
        let github = line_comment("```suggestion\na\nb\n```", 12, Some(10));
        let change = suggested_change(&github).unwrap();
        assert_eq!((change.start, change.end), (10, 12));
        // GitLab: the offsets count from the last line, whatever the range.
        let gitlab = line_comment("```suggestion:-2+0\na\n```", 12, Some(10));
        let change = suggested_change(&gitlab).unwrap();
        assert_eq!((change.start, change.end), (10, 12));
        // A range from a removed line has no first new line to replace from.
        let mut across = line_comment("```suggestion\na\n```", 12, None);
        across.old_start_line = Some(11);
        assert_eq!(suggested_change(&across), None);
    }

    fn range_file() -> ChangedFile {
        // Rows: 0 @@, 1 keep (10/10), 2 -gone (11/-), 3 +first (-/11),
        // 4 +second (-/12), 5 keep (12/13), 6 @@, 7 +late (-/40).
        changed_file(
            "src/sync.rs",
            Some(
                "@@ -10,3 +10,4 @@\n keep\n-gone\n+first\n+second\n keep\n@@ -30,0 +40,1 @@\n+late"
                    .into(),
            ),
        )
    }

    #[test]
    fn picks_a_range_of_diff_lines_in_one_hunk() {
        let file = range_file();
        let ((first, last), target) = range_target(&file, 4, 2).unwrap();
        assert_eq!((first, last), (2, 4));
        assert_eq!((target.old_line, target.new_line), (None, Some(12)));
        let start = target.start.unwrap();
        assert_eq!((start.old_line, start.new_line), (Some(11), None));
        // GitLab's positions: the removed line sits before new 11, the
        // added one after old 11.
        assert_eq!(start.start_position, (11, 11));
        assert_eq!(start.end_position, (12, 12));
        assert_eq!(target_lines_text(&target), "old line 11 to line 12");

        // A drag past the hunk stops at its edge, and the header is left off.
        let ((first, last), target) = range_target(&file, 3, 7).unwrap();
        assert_eq!((first, last), (3, 5));
        assert_eq!(target_lines_text(&target), "lines 11–13");
        let ((first, _), _) = range_target(&file, 3, 0).unwrap();
        assert_eq!(first, 1);

        // One row is a comment on one line.
        let (_, target) = range_target(&file, 7, 7).unwrap();
        assert_eq!(target.start, None);
        assert_eq!(target.new_line, Some(40));
        assert!(range_target(&file, 0, 0).is_none(), "a header is no line");
    }

    #[test]
    fn names_the_lines_a_comment_covers() {
        assert_eq!(lines_text(None, (None, Some(7))), "line 7");
        assert_eq!(lines_text(None, (Some(4), None)), "old line 4");
        assert_eq!(lines_text(None, (None, None)), "outdated");
        assert_eq!(
            lines_text(Some((None, Some(12))), (None, Some(18))),
            "lines 12–18"
        );
        assert_eq!(
            lines_text(Some((Some(3), None)), (Some(5), None)),
            "old lines 3–5"
        );
        assert_eq!(
            lines_text(Some((None, Some(7))), (None, Some(7))),
            "line 7",
            "a range of one line"
        );
        let mut comment = line_comment("Hm", 18, Some(12));
        assert_eq!(capitalize(&comment_lines_text(&comment)), "Lines 12–18");
        comment.start_line = None;
        comment.old_start_line = Some(11);
        assert_eq!(comment_lines_text(&comment), "old line 11 to line 18");
    }

    fn first_mark(file: &ChangedFile) -> String {
        let text = file.patch.as_deref().map_or_else(
            || format!("{}+{}-{}", file.path, file.additions, file.deletions),
            str::to_owned,
        );
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{}\u{0}{hash:016x}", file.path)
    }

    fn changed_file(name: &str, patch: Option<String>) -> ChangedFile {
        ChangedFile {
            path: name.into(),
            old_path: None,
            change: FileChange::Modified,
            additions: 3,
            deletions: 1,
            patch,
        }
    }

    #[test]
    fn works_out_a_files_facts_once() {
        let long: String = std::iter::once("@@ -1,600 +1,601 @@\n".to_owned())
            .chain((0..600).map(|n| format!("+line {n}\n")))
            .collect();
        for file in [
            changed_file("src/sync.rs", Some("@@ -1 +1 @@\n-a\n+b\n".into())),
            changed_file("big.rs", Some(long)),
            changed_file("empty.rs", Some(String::new())),
            changed_file("image.png", None),
        ] {
            let facts = FileFacts::new(&file);
            assert_eq!(facts.mark, first_mark(&file), "{}", file.path);
            assert_eq!(facts.mark, ReviewProgress::mark(&file));
            let patch = file.patch.as_deref().unwrap_or_default();
            assert_eq!(facts.lines, patch.lines().count());
            assert_eq!(facts.numbers, line_numbers(patch));
            let read: Vec<&str> = facts
                .rows(patch, 0..usize::MAX)
                .map(|(_, line, _)| line)
                .collect();
            assert_eq!(read, patch.lines().collect::<Vec<_>>());
        }
        assert_eq!(
            ReviewProgress::mark(&changed_file("a.rs", Some(String::new()))),
            "a.rs\u{0}cbf29ce484222325"
        );
    }
}
