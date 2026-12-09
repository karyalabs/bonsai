//! Comments written here but not sent, kept on this Mac (see
//! [`crate::pending_comments`]) so they outlast the tab and the app: the
//! comment being written on each item, and the line comments held back
//! for a review, each with the head commit it was written on.

use std::time::Duration;

use bonsai_providers::DraftComment;
use gpui_kit::{App, Context};

use super::{Availability, HostedKind, HostedView};
use crate::pending_comments::{self, HeldComment, Unsent};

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
        // The commit the files shown were read for, which the list's head
        // may already be past.
        let head = match self.files_head.get(&number) {
            Some(head) => head.clone(),
            None => self.head_of(number).map(str::to_owned),
        };
        self.drafts
            .entry(number)
            .or_default()
            .push(HeldComment { draft, head });
        self.keep_unsent_now(number, cx);
    }
}
