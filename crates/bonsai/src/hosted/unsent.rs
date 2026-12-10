//! Comments written here but not sent, kept on this Mac (see
//! [`crate::pending_comments`]) so they outlast the tab and the app: the
//! comment being written on each item, and the line comments held back
//! for a review, each with the head commit it was written on.

use std::{collections::HashMap, time::Duration};

use bonsai_providers::{DraftComment, LineTarget};
use gpui_kit::{App, AppContext as _, Context};

use super::{Availability, Files, HostedKind, HostedView, lines::line_numbers_iter};
use crate::{
    pending_comments::{self, CONTEXT_LINES, HeldComment, LineContext, Unsent},
    review_progress::ReviewProgress,
};

/// How long typing must pause before the comment being written is kept.
const KEEP_AFTER: Duration = Duration::from_millis(400);

impl HostedView {
    /// Reads what was left unsent in the repository now shown, in place of
    /// what was unsent in the last one, which is kept first.
    pub(super) fn load_unsent(&mut self, cx: &mut Context<Self>) {
        if let Some(number) = self.composer_for {
            self.keep_unsent_now(number, cx);
        }
        self.keep_unsent = None;
        self.unsent.clear();
        self.drafts.clear();
        self.unsent_kept.clear();
        self.composer_for = None;
        self.unsent_scope = match &self.availability {
            Availability::Ready(target) => Some(pending_comments::scope(
                &target.connected.account.host,
                &target.connected.account.username,
                &target.full_name,
                self.kind == HostedKind::PullRequests,
            )),
            _ => None,
        };
        let Some(scope) = &self.unsent_scope else {
            return;
        };
        let path = pending_comments::path(&self.env.accounts_path);
        for (number, kept) in pending_comments::load(&path, scope) {
            if !kept.comment.trim().is_empty() {
                self.unsent.insert(number, kept.comment.clone());
            }
            if !kept.drafts.is_empty() {
                self.drafts.insert(number, kept.drafts.clone());
            }
            self.unsent_kept.insert(number, kept);
        }
    }

    /// What's unsent on item `number` now.
    fn unsent_now(&self, number: u64, cx: &App) -> Unsent {
        let comment = match (&self.composer, self.composer_for == Some(number)) {
            (Some(composer), true) => composer.read(cx).value().to_string(),
            _ => self.unsent.get(&number).cloned().unwrap_or_default(),
        };
        Unsent {
            comment: if comment.trim().is_empty() {
                String::new()
            } else {
                comment
            },
            drafts: self.drafts.get(&number).cloned().unwrap_or_default(),
            saved: 0,
        }
    }

    /// Keeps what's unsent on item `number` on this Mac, or forgets it
    /// once there is none.
    pub(super) fn keep_unsent_now(&mut self, number: u64, cx: &App) {
        let Some(scope) = &self.unsent_scope else {
            return;
        };
        let now = self.unsent_now(number, cx);
        let kept = self.unsent_kept.get(&number);
        if kept.is_some_and(|kept| kept.comment == now.comment && kept.drafts == now.drafts)
            || (kept.is_none() && now.is_empty())
        {
            return;
        }
        pending_comments::save(
            &pending_comments::path(&self.env.accounts_path),
            scope,
            number,
            &now,
        );
        if now.is_empty() {
            self.unsent_kept.remove(&number);
        } else {
            self.unsent_kept.insert(number, now);
        }
    }

    /// Keeps the comment being written at once, as the view or the app
    /// goes before typing has paused.
    pub(super) fn keep_written(&mut self, cx: &App) {
        if let Some(number) = self.composer_for {
            self.keep_unsent_now(number, cx);
        }
    }

    /// Keeps the comment being written once typing pauses.
    pub(super) fn keep_unsent_soon(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.composer_for else {
            return;
        };
        self.keep_unsent = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEEP_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.composer_for == Some(number) {
                    this.keep_unsent_now(number, cx);
                }
            });
        }));
    }

    /// Line comments held back to send with a review of pull request
    /// `number`, with the head commit each was written on.
    #[must_use]
    pub fn drafts(&self, number: u64) -> &[HeldComment] {
        self.drafts.get(&number).map_or(&[], Vec::as_slice)
    }

    /// Pull request `number`'s head commit, as the list has it.
    pub(super) fn head_of(&self, number: u64) -> Option<&str> {
        self.item(number)?.pull.as_ref()?.head_sha.as_deref()
    }

    /// Whether `draft`, held back on pull request `number`, was written on
    /// an older commit than its head now. It stays, but isn't sent: the
    /// line it names may hold something else now.
    #[must_use]
    pub fn is_stale_draft(&self, number: u64, draft: &HeldComment) -> bool {
        draft.is_stale(self.head_of(number))
    }

    /// Whether `draft` was put on its line by following the line
    /// through a push, among lines that are no longer all as they were:
    /// it says "Moved, check its line", and isn't sent before its line
    /// is confirmed ([`Self::confirm_draft`]) or it is moved by hand.
    #[must_use]
    pub fn awaits_check(&self, number: u64, draft: &HeldComment) -> bool {
        draft.moved && !self.is_stale_draft(number, draft)
    }

    /// Whether a review of pull request `number` sends `draft`: it was
    /// written on its head commit, or followed its line there with
    /// nothing left to check.
    fn is_sendable(&self, number: u64, draft: &HeldComment) -> bool {
        !draft.moved && !self.is_stale_draft(number, draft)
    }

    /// The held-back line comments of pull request `number` that a
    /// review sends, as they are held.
    pub(super) fn sendable_drafts(&self, number: u64) -> Vec<HeldComment> {
        self.drafts(number)
            .iter()
            .filter(|d| self.is_sendable(number, d))
            .cloned()
            .collect()
    }

    /// The held-back line comments of pull request `number` written on its
    /// head commit, which a review sends.
    #[must_use]
    pub fn current_drafts(&self, number: u64) -> Vec<DraftComment> {
        self.drafts(number)
            .iter()
            .filter(|d| self.is_sendable(number, d))
            .map(|d| d.draft.clone())
            .collect()
    }

    /// Holds `draft` back to send with a review of pull request `number`,
    /// on its head commit now.
    pub(super) fn hold_draft(&mut self, number: u64, draft: DraftComment, cx: &Context<Self>) {
        let anchor = self.anchor_of(number, &draft.target);
        let mut held = HeldComment::new(draft, None);
        anchor.tie(&mut held);
        self.drafts.entry(number).or_default().push(held);
        self.keep_unsent_now(number, cx);
    }

    /// What ties a comment on `target` to pull request `number`'s diff
    /// as it is read now: the head commit, the file's mark, the line's
    /// text and what is around it.
    fn anchor_of(&self, number: u64, target: &LineTarget) -> Anchor {
        // The commit the files shown were read for, which the list's head
        // may already be past.
        let head = match self.files_head.get(&number) {
            Some(head) => head.clone(),
            None => self.head_of(number).map(str::to_owned),
        };
        let mut anchor = Anchor {
            head,
            ..Anchor::default()
        };
        let Some(Files::Loaded(files)) = self.files.get(&number) else {
            return anchor;
        };
        let Some(i) = files.iter().position(|file| file.path == target.path) else {
            return anchor;
        };
        let file = &files[i];
        // The mark was worked out as the files came in: the diff isn't
        // hashed again for each comment.
        anchor.mark = Some(
            match self
                .file_facts
                .get(&number)
                .filter(|facts| facts.len() == files.len())
            {
                Some(facts) => facts[i].mark.clone(),
                None => ReviewProgress::mark(file),
            },
        );
        if let Some(patch) = file.patch.as_deref()
            && let Some(row) =
                line_numbers_iter(patch).position(|at| at == (target.old_line, target.new_line))
        {
            let (line, context) = line_and_context(patch, row);
            anchor.line = Some(line);
            anchor.context = Some(context);
        }
        anchor
    }

    /// Whether line comments held back on an older commit of pull
    /// request `number` wait for its head's files, to be put on the
    /// lines a push left them (see [`Self::reanchor_drafts`]): the files
    /// are read for that even while they don't show. Not for comments
    /// that can follow nothing (kept before a comment was tied to its
    /// file and line): before, every file was read for those too, to no
    /// end.
    pub(super) fn drafts_await_files(&self, number: u64) -> bool {
        let Some(head) = self.head_of(number) else {
            return false;
        };
        self.files_head
            .get(&number)
            .and_then(|read| read.as_deref())
            != Some(head)
            && self.drafts(number).iter().any(|held| {
                held.is_stale(Some(head)) && (held.mark.is_some() || held.line.is_some())
            })
    }

    /// Pull request `number`'s files are in for a new head commit: the
    /// line comments held back on an older one follow their lines to
    /// it, where that is sure.
    ///
    /// - One on a file whose diff is as it was is on the same line.
    /// - In a diff that changed, one on a single line follows the line
    ///   only if no other line of the old diff read the same, one line
    ///   of the new diff does, and the line just above or just below it
    ///   is as it was. With all of the [`CONTEXT_LINES`] lines above and
    ///   below as they were it is sent as any other. Otherwise it is
    ///   put there marked "Moved, check its line", and isn't sent until
    ///   that is confirmed.
    /// - Any other stays behind, marked, to be moved by hand: one on
    ///   several lines, one whose line reads like another, one with
    ///   nothing around it left, one kept without what was around it.
    ///
    /// Before, a comment went to any line that read the same in the new
    /// diff, though the old diff had several (a closing brace), or the
    /// line was gone and its twin added elsewhere.
    ///
    /// Not while a review of the pull request is being sent: the
    /// comments it sends stay as they were sent, and follow their lines
    /// once it is done.
    ///
    /// [`CONTEXT_LINES`]: crate::pending_comments::CONTEXT_LINES
    pub(super) fn reanchor_drafts(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.reviewing == Some(number) {
            return;
        }
        let Some(Some(head)) = self.files_head.get(&number).cloned() else {
            return;
        };
        let Some(Files::Loaded(files)) = self.files.get(&number) else {
            return;
        };
        let facts = self
            .file_facts
            .get(&number)
            .filter(|facts| facts.len() == files.len());
        let Some(waiting) = self.drafts.get(&number) else {
            return;
        };
        // On the same lines, and to look for in a diff that changed:
        // each file's diff once, however many comments wait on it.
        let mut same = Vec::new();
        let mut changed: HashMap<usize, (String, String, Vec<Looked>)> = HashMap::new();
        for draft in waiting {
            if !draft.is_stale(Some(&head)) {
                continue;
            }
            let Some(i) = files
                .iter()
                .position(|file| file.path == draft.draft.target.path)
            else {
                continue;
            };
            let mark = facts.map_or_else(
                || ReviewProgress::mark(&files[i]),
                |facts| facts[i].mark.clone(),
            );
            if draft.mark.as_deref() == Some(mark.as_str()) {
                same.push(draft.id);
            } else if draft.draft.target.start.is_none()
                && let (Some(line), Some(context)) = (&draft.line, &draft.context)
                && context.unique
                && let Some(patch) = &files[i].patch
            {
                changed
                    .entry(i)
                    .or_insert_with(|| (patch.clone(), mark, Vec::new()))
                    .2
                    .push(Looked {
                        id: draft.id,
                        was_head: draft.head.clone(),
                        line: line.clone(),
                        context: context.clone(),
                    });
            }
        }
        if !same.is_empty() {
            let waiting = self.drafts.entry(number).or_default();
            for held in waiting.iter_mut().filter(|held| same.contains(&held.id)) {
                held.head = Some(head.clone());
            }
            self.keep_unsent_now(number, cx);
            cx.notify();
        }
        if changed.is_empty() {
            return;
        }
        // Each diff is read whole, off the main thread.
        let found = cx.background_spawn(async move {
            let mut found = Vec::new();
            for (patch, mark, looked) in changed.into_values() {
                for looked in looked {
                    if let Some(follows) = follow_line(&patch, &looked.line, &looked.context) {
                        found.push((looked, follows, mark.clone()));
                    }
                }
            }
            found
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let found = found.await;
            if found.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                // Only as they still are: one removed, sent or moved by
                // hand meanwhile is left.
                if let Some(waiting) = this.drafts.get_mut(&number) {
                    for (looked, follows, mark) in found {
                        let Some(draft) = waiting.iter_mut().find(|draft| {
                            draft.id == looked.id
                                && draft.head == looked.was_head
                                && draft.line.as_deref() == Some(looked.line.as_str())
                        }) else {
                            continue;
                        };
                        draft.draft.target.old_line = follows.at.0;
                        draft.draft.target.new_line = follows.at.1;
                        draft.head = Some(head.clone());
                        draft.mark = Some(mark);
                        draft.context = Some(follows.context);
                        draft.moved = !follows.exact;
                    }
                }
                this.keep_unsent_now(number, cx);
                cx.notify();
            });
        }));
    }

    /// The line a held-back comment was moved to with its line is the
    /// right one: it is sent with the review as any other.
    pub fn confirm_draft(&mut self, number: u64, index: usize, cx: &mut Context<Self>) {
        if let Some(held) = self
            .drafts
            .get_mut(&number)
            .and_then(|held| held.get_mut(index))
            && held.moved
        {
            held.moved = false;
            self.keep_unsent_now(number, cx);
            cx.notify();
        }
    }

    /// Puts the held-back line comment `id` of pull request `number` on
    /// `target`, a line of its diff as it is now.
    pub(super) fn place_draft(
        &mut self,
        number: u64,
        id: u64,
        target: LineTarget,
        cx: &mut Context<Self>,
    ) {
        let anchor = self.anchor_of(number, &target);
        if let Some(held) = self
            .drafts
            .get_mut(&number)
            .and_then(|held| held.iter_mut().find(|held| held.id == id))
        {
            held.draft.target = target;
            anchor.tie(held);
        }
        self.moving_draft = None;
        self.picking_lines = false;
        self.line_target = None;
        self.line_selection = None;
        self.keep_unsent_now(number, cx);
        cx.notify();
    }
}

/// What ties a held-back comment to a line of a diff as it is read.
#[derive(Default)]
struct Anchor {
    head: Option<String>,
    mark: Option<String>,
    line: Option<String>,
    context: Option<LineContext>,
}

impl Anchor {
    /// Ties `held` to the line, picked by hand: nothing is left to
    /// check.
    fn tie(self, held: &mut HeldComment) {
        held.head = self.head;
        held.mark = self.mark;
        held.line = self.line;
        held.context = self.context;
        held.moved = false;
    }
}

/// A held-back comment looked for in a diff that changed: which, as it
/// was when the looking started, and what its line read and had around
/// it.
struct Looked {
    id: u64,
    was_head: Option<String>,
    line: String,
    context: LineContext,
}

/// Where a line is in a diff that changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Follows {
    /// Its old and new line numbers.
    pub(super) at: (Option<u32>, Option<u32>),
    /// Whether everything kept of what was around it is as it was.
    pub(super) exact: bool,
    /// What is around it now.
    pub(super) context: LineContext,
}

/// Row `row` of `patch` as the diff has it, and what is around it: up
/// to [`CONTEXT_LINES`] lines above and below in its hunk, nearest
/// first, and whether no other line of the diff reads the same.
pub(super) fn line_and_context(patch: &str, row: usize) -> (String, LineContext) {
    let lines: Vec<&str> = patch.lines().collect();
    let line = lines.get(row).copied().unwrap_or_default();
    let in_hunk = |line: &&&str| !line.starts_with("@@");
    let above = lines[..row.min(lines.len())]
        .iter()
        .rev()
        .take_while(in_hunk)
        .take(CONTEXT_LINES)
        .map(|line| (*line).to_owned())
        .collect();
    let below = lines
        .iter()
        .skip(row + 1)
        .take_while(in_hunk)
        .take(CONTEXT_LINES)
        .map(|line| (*line).to_owned())
        .collect();
    let unique = lines
        .iter()
        .zip(line_numbers_iter(patch))
        .filter(|(text, at)| **text == line && *at != (None, None))
        .count()
        == 1;
    (
        line.to_owned(),
        LineContext {
            above,
            below,
            unique,
        },
    )
}

/// Where the line that read `line` (with its `+`, `-` or space) with
/// `context` around it is in `patch`, a later diff of its file: `None`
/// unless that can be told.
///
/// The rule is a cautious one, as a comment sent on the wrong line
/// can't be taken back: the line was the only one that read so in the
/// old diff, is the only one in the new, and the line just above or
/// just below it is as it was (a line with neither has nothing to tell
/// it by, unless it had neither before). It is `exact` when all that
/// was kept above and below is as it was.
pub(super) fn follow_line(patch: &str, line: &str, context: &LineContext) -> Option<Follows> {
    if !context.unique {
        return None;
    }
    let mut found = None;
    for (row, (text, at)) in patch.lines().zip(line_numbers_iter(patch)).enumerate() {
        if text == line && at != (None, None) {
            if found.is_some() {
                return None;
            }
            found = Some((row, at));
        }
    }
    let (row, at) = found?;
    let (_, now) = line_and_context(patch, row);
    let exact = now.above == context.above && now.below == context.below;
    let beside = |was: &[String], now: &[String]| matches!((was.first(), now.first()), (Some(was), Some(now)) if was == now);
    (exact || beside(&context.above, &now.above) || beside(&context.below, &now.below)).then_some(
        Follows {
            at,
            exact,
            context: now,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{follow_line, line_and_context};

    /// A line's old and new line numbers.
    type At = (Option<u32>, Option<u32>);

    /// Where the line at `row` of `was` is in `now`: its line numbers,
    /// and whether everything around it is as it was.
    fn follows(was: &str, row: usize, now: &str) -> Option<(At, bool)> {
        let (line, context) = line_and_context(was, row);
        follow_line(now, &line, &context).map(|found| (found.at, found.exact))
    }

    #[test]
    fn keeps_what_is_around_a_line() {
        let patch = "@@ -1,2 +1,2 @@\n a\n }\n@@ -8,4 +8,5 @@\n one\n+two\n three\n }\n five";
        let (line, context) = line_and_context(patch, 6);
        assert_eq!(line, " three");
        // Nearest first, and not past its hunk's start.
        assert_eq!(context.above, ["+two", " one"]);
        assert_eq!(context.below, [" }", " five"]);
        assert!(context.unique);
        let (line, context) = line_and_context(patch, 4);
        assert_eq!((line.as_str(), context.above.len()), (" one", 0));
        // A closing brace is there twice.
        assert!(!line_and_context(patch, 2).1.unique);
        // An added line reading the same as a kept one is another line.
        let twins = "@@ -1,2 +1,3 @@\n x\n+x\n y";
        assert!(line_and_context(twins, 1).1.unique);
    }

    #[test]
    fn follows_a_line_that_moved_with_what_is_around_it() {
        let was = "@@ -1,4 +1,5 @@\n one\n+two\n three\n four\n five";
        // A line added above: everything around `four` is as it was.
        let now = "@@ -1,4 +1,6 @@\n+zero\n one\n+two\n three\n four\n five";
        assert_eq!(follows(was, 4, now), Some(((Some(3), Some(5)), true)));
        // The line above `three` rewritten: it moved, to be checked.
        let now = "@@ -1,4 +1,6 @@\n+zero\n one\n+2\n three\n four\n five";
        assert_eq!(follows(was, 3, now), Some(((Some(2), Some(4)), false)));
        // Its own text rewritten: gone.
        assert_eq!(follows(was, 2, now), None);
        // A hunk's header is no line.
        assert_eq!(follows(was, 0, was), None);
    }

    /// A line that read the same at several places of the old diff
    /// can't be told from the others in the new one, though only one
    /// is left there.
    #[test]
    fn doesnt_follow_a_line_duplicated_in_the_old_diff() {
        let was = "@@ -1,5 +1,6 @@\n fn a() {\n }\n+fn b() {\n }\n fn c() {\n }";
        let now = "@@ -1,3 +1,4 @@\n+use x;\n fn c() {\n }\n mod more;";
        for row in [2, 4, 6] {
            assert_eq!(follows(was, row, now), None, "row {row}");
        }
        // Nor one that is there twice now.
        let was = "@@ -1,2 +1,2 @@\n a\n }";
        let now = "@@ -1,3 +1,3 @@\n a\n }\n }";
        assert_eq!(follows(was, 2, now), None);
    }

    /// A removed line whose twin is removed elsewhere, or an added one
    /// whose twin is added elsewhere, isn't the same line: nothing
    /// around it is as it was.
    #[test]
    fn doesnt_follow_a_twin_elsewhere() {
        let was = "@@ -1,4 +1,5 @@\n one\n+let x = 1;\n three\n four\n five";
        let now = "@@ -7,3 +7,4 @@\n seven\n eight\n+let x = 1;\n nine";
        assert_eq!(follows(was, 2, now), None);
        let was = "@@ -1,4 +1,3 @@\n one\n-let x = 1;\n three\n four";
        let now = "@@ -7,4 +7,3 @@\n seven\n eight\n-let x = 1;\n nine";
        assert_eq!(follows(was, 2, now), None);
        // Under the same line above, it is found, to be checked.
        let now = "@@ -1,3 +1,4 @@\n one\n-let x = 1;\n 3\n four";
        assert_eq!(follows(was, 2, now), Some(((Some(2), None), false)));
    }
}
