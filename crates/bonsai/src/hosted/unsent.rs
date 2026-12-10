//! Comments written here but not sent, kept on this Mac (see
//! [`crate::pending_comments`]) so they outlast the tab and the app: the
//! comment being written on each item, and the line comments held back
//! for a review, each with the head commit it was written on.

use std::time::Duration;

use bonsai_providers::{DraftComment, LineTarget};
use gpui_kit::{App, AppContext as _, Context};

use super::{Availability, Files, HostedKind, HostedView, lines::line_numbers_iter};
use crate::{
    pending_comments::{self, HeldComment, Unsent},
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

    /// The held-back line comments of pull request `number` written on its
    /// head commit, which a review sends.
    #[must_use]
    pub fn current_drafts(&self, number: u64) -> Vec<DraftComment> {
        self.drafts(number)
            .iter()
            .filter(|d| !self.is_stale_draft(number, d))
            .map(|d| d.draft.clone())
            .collect()
    }

    /// Holds `draft` back to send with a review of pull request `number`,
    /// on its head commit now.
    pub(super) fn hold_draft(&mut self, number: u64, draft: DraftComment, cx: &Context<Self>) {
        let (head, mark, line) = self.anchor_of(number, &draft.target);
        self.drafts.entry(number).or_default().push(HeldComment {
            draft,
            head,
            mark,
            line,
        });
        self.keep_unsent_now(number, cx);
    }

    /// What ties a comment on `target` to pull request `number`'s diff
    /// as it is read now: the head commit, the file's mark and the
    /// line's text.
    fn anchor_of(
        &self,
        number: u64,
        target: &LineTarget,
    ) -> (Option<String>, Option<String>, Option<String>) {
        // The commit the files shown were read for, which the list's head
        // may already be past.
        let head = match self.files_head.get(&number) {
            Some(head) => head.clone(),
            None => self.head_of(number).map(str::to_owned),
        };
        let Some(Files::Loaded(files)) = self.files.get(&number) else {
            return (head, None, None);
        };
        let Some(file) = files.iter().find(|file| file.path == target.path) else {
            return (head, None, None);
        };
        let line = file.patch.as_deref().and_then(|patch| {
            patch
                .lines()
                .zip(line_numbers_iter(patch))
                .find(|(_, at)| *at == (target.old_line, target.new_line))
                .map(|(line, _)| line.to_owned())
        });
        (head, Some(ReviewProgress::mark(file)), line)
    }

    /// Whether line comments held back on an older commit of pull
    /// request `number` wait for its head's files, to be put on the
    /// lines a push left them (see [`Self::reanchor_drafts`]): the files
    /// are read for that even while they don't show.
    pub(super) fn drafts_await_files(&self, number: u64) -> bool {
        let Some(head) = self.head_of(number) else {
            return false;
        };
        self.files_head
            .get(&number)
            .and_then(|read| read.as_deref())
            != Some(head)
            && self
                .drafts(number)
                .iter()
                .any(|held| held.is_stale(Some(head)))
    }

    /// Pull request `number`'s files are in for a new head commit: the
    /// line comments held back on an older one follow their lines to
    /// it. One on a file whose diff is as it was is on the same line.
    /// In a diff that changed, one whose line reads the same at one
    /// place only is on that line now. Any other stays behind, marked,
    /// to be moved by hand. Before, any push left every held-back
    /// comment unsendable, also on files it didn't touch.
    pub(super) fn reanchor_drafts(&mut self, number: u64, cx: &mut Context<Self>) {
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
        // On the same lines, and to look for in a diff that changed.
        let mut same = Vec::new();
        let mut moved: Vec<(HeldComment, String, String)> = Vec::new();
        for (at, draft) in waiting.iter().enumerate() {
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
                same.push(at);
            } else if draft.draft.target.start.is_none()
                && draft.line.is_some()
                && let Some(patch) = &files[i].patch
            {
                moved.push((draft.clone(), patch.clone(), mark));
            }
        }
        if !same.is_empty() {
            let waiting = self.drafts.entry(number).or_default();
            for at in same {
                waiting[at].head = Some(head.clone());
            }
            self.keep_unsent_now(number, cx);
            cx.notify();
        }
        if moved.is_empty() {
            return;
        }
        // Each diff is read whole, off the main thread.
        let found = cx.background_spawn(async move {
            moved
                .into_iter()
                .filter_map(|(was, patch, mark)| {
                    let (old_line, new_line) = moved_line(&patch, was.line.as_deref()?)?;
                    let mut now = was.clone();
                    now.draft.target.old_line = old_line;
                    now.draft.target.new_line = new_line;
                    now.head = Some(head.clone());
                    now.mark = Some(mark);
                    Some((was, now))
                })
                .collect::<Vec<_>>()
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let found = found.await;
            if found.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                // Only as they still are: one removed or moved by hand
                // meanwhile is left.
                if let Some(waiting) = this.drafts.get_mut(&number) {
                    for (was, now) in found {
                        if let Some(at) = waiting.iter().position(|draft| *draft == was) {
                            waiting[at] = now;
                        }
                    }
                }
                this.keep_unsent_now(number, cx);
                cx.notify();
            });
        }));
    }

    /// Puts held-back line comment `index` of pull request `number` on
    /// `target`, a line of its diff as it is now.
    pub(super) fn place_draft(
        &mut self,
        number: u64,
        index: usize,
        target: LineTarget,
        cx: &mut Context<Self>,
    ) {
        let (head, mark, line) = self.anchor_of(number, &target);
        if let Some(held) = self
            .drafts
            .get_mut(&number)
            .and_then(|held| held.get_mut(index))
        {
            held.draft.target = target;
            held.head = head;
            held.mark = mark;
            held.line = line;
        }
        self.moving_draft = None;
        self.picking_lines = false;
        self.line_target = None;
        self.line_selection = None;
        self.keep_unsent_now(number, cx);
        cx.notify();
    }
}

/// Where the line that reads `line` (with its `+`, `-` or space) is in
/// `patch`, as its old and new line numbers, when it is there once: a
/// line that isn't there, or that reads the same in several places,
/// can't be told.
pub(super) fn moved_line(patch: &str, line: &str) -> Option<(Option<u32>, Option<u32>)> {
    let mut found = None;
    for (text, at) in patch.lines().zip(line_numbers_iter(patch)) {
        if text == line && at != (None, None) {
            if found.is_some() {
                return None;
            }
            found = Some(at);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::moved_line;

    #[test]
    fn finds_a_line_that_moved_when_it_is_there_once() {
        let patch = "@@ -1,4 +1,6 @@\n+zero\n one\n+2\n three\n four\n-five\n+three";
        // Further down, on both sides.
        assert_eq!(moved_line(patch, " three"), Some((Some(2), Some(4))));
        // An added line reading the same is another line.
        assert_eq!(moved_line(patch, "+three"), Some((None, Some(6))));
        assert_eq!(moved_line(patch, "-five"), Some((Some(4), None)));
        // Gone.
        assert_eq!(moved_line(patch, "+two"), None);
        // There twice: no telling which.
        assert_eq!(moved_line("@@ -1,2 +1,2 @@\n }\n }", " }"), None);
        // A hunk's header is no line.
        assert_eq!(moved_line(patch, "@@ -1,4 +1,6 @@"), None);
    }
}
