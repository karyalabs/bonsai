//! Merging a pull request: the method, previewing the merge locally,
//! updating the branch, auto-merge, and the merge itself.

use bonsai_git::MergePreview;
use bonsai_providers::{ItemState, MergeMethod};
use gpui_kit::{App, AppContext as _, Context};

use super::{Availability, HostedView, checks::RERUN_SETTLE};

/// The pull request a merge preview is for, and the base and head
/// revisions it merged: it is worked out again when either moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeKey {
    pub number: u64,
    pub base: String,
    pub head: String,
    /// The head's remote-tracking branch, for when the head commit hasn't
    /// been fetched.
    pub fallback: Option<String>,
}

pub(super) const MERGE_METHODS: [(MergeMethod, &str, &str); 3] = [
    (MergeMethod::Merge, "Merge", "Merge Pull Request"),
    (MergeMethod::Squash, "Squash", "Squash and Merge"),
    (MergeMethod::Rebase, "Rebase", "Rebase and Merge"),
];

impl HostedView {
    pub fn set_merge_method(&mut self, method: MergeMethod, cx: &mut Context<Self>) {
        self.merge_method = method;
        cx.notify();
    }

    /// The revisions a merge preview of the selected open pull request
    /// would merge: its base's remote-tracking branch, and its head commit,
    /// or the head's remote-tracking branch when the host doesn't report
    /// one. `None` when the base hasn't been fetched.
    fn merge_key(&self, cx: &App) -> Option<MergeKey> {
        let item = self.selected()?;
        let pull = item.pull.as_ref()?;
        if item.state != ItemState::Open {
            return None;
        }
        let Availability::Ready(target) = &self.availability else {
            return None;
        };
        let snapshot = self.model.read(cx).snapshot()?;
        let tracking = |name: &str| {
            snapshot
                .remote_branches
                .iter()
                .find(|b| b.remote == target.remote && b.name == name)
                .map(|b| b.oid.as_str().to_owned())
        };
        let base = tracking(&pull.base)?;
        let fallback = if pull.head_fork.is_none() {
            tracking(&pull.head)
        } else {
            None
        };
        let head = pull.head_sha.clone().or_else(|| fallback.clone())?;
        Some(MergeKey {
            number: item.number,
            base,
            head,
            fallback,
        })
    }

    /// Works out what merging the selected pull request would meet, when
    /// it or its branches have changed since the last time.
    pub(super) fn load_merge_preview(&mut self, cx: &mut Context<Self>) {
        let key = self.merge_key(cx);
        if self.merge_preview.as_ref().map(|(k, _)| k) == key.as_ref() {
            return;
        }
        let Some(key) = key else {
            self.merge_preview = None;
            self.merge_preview_task = None;
            return;
        };
        self.merge_preview = Some((key.clone(), None));
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let key = key.clone();
            // A head commit that hasn't been fetched yet has no preview,
            // unless its branch's last fetched commit stands in.
            async move {
                repository
                    .merge_preview(&key.base, &key.head)
                    .ok()
                    .or_else(|| {
                        let fallback = key.fallback.as_ref()?;
                        repository.merge_preview(&key.base, fallback).ok()
                    })
            }
        });
        self.merge_preview_task = Some(cx.spawn(async move |this, cx| {
            let preview = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some((shown, slot)) = &mut this.merge_preview
                    && *shown == key
                {
                    *slot = preview;
                    cx.notify();
                }
            });
        }));
    }

    /// What merging the selected pull request would meet, once worked out.
    #[must_use]
    pub fn merge_preview(&self) -> Option<&MergePreview> {
        let (key, preview) = self.merge_preview.as_ref()?;
        (Some(key.number) == self.selected).then_some(preview.as_ref()?)
    }

    /// Whether the selected pull request's host can bring its branch up to
    /// date.
    pub(super) fn can_update_branch(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_update_branch())
    }

    /// Asks the host to bring the selected pull request's branch up to date
    /// with its base, then fetches and reloads the list once it has had a
    /// moment to.
    pub fn update_branch(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        if self.updating_branch.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.updating_branch = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .update_branch(&api, &target.full_name, number)
                .await;
            if result.is_ok() {
                cx.background_executor().timer(RERUN_SETTLE).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.updating_branch = None;
                match result {
                    Ok(()) => {
                        let remote = target.remote.clone();
                        this.model.update(cx, |model, cx| {
                            model.run_network(
                                format!("Fetch {remote}"),
                                move |repository, progress, cancel| {
                                    repository.fetch(
                                        Some(&remote),
                                        false,
                                        Some(progress),
                                        Some(cancel),
                                    )
                                },
                                cx,
                            );
                        });
                        this.checks.remove(&number);
                        this.readiness.remove(&number);
                        this.reload(cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
    }

    /// Whether the selected pull request's host can merge it once its
    /// checks pass.
    pub(super) fn can_auto_merge(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_auto_merge())
    }

    /// Has the host merge the selected pull request with the chosen method
    /// once its checks pass, or stop waiting to.
    pub fn set_auto_merge(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        if self.setting_auto_merge.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let options = self
            .selected()
            .filter(|_| on)
            .map(|item| self.merge_options(item, cx));
        // No options would turn it off.
        if on && options.is_none() {
            return;
        }
        self.setting_auto_merge = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_auto_merge(&api, &target.full_name, number, options.as_ref())
                .await;
            let _ = this.update(cx, |this, cx| {
                this.setting_auto_merge = None;
                match result {
                    Ok(()) => {
                        if let Some(pull) = this.item_mut(number).and_then(|i| i.pull.as_mut()) {
                            pull.auto_merge = on;
                        }
                        this.reread_events(number, cx);
                    }
                    Err(error) => {
                        if matches!(error, bonsai_providers::Error::HeadMoved) {
                            this.refresh_pull(number, cx);
                        }
                        this.action_error = Some((number, error.to_string().into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The host has said how pull request `number`'s base branch takes
    /// merges: a merge asked for while it hadn't goes now, unless the
    /// branch has a merge queue or something holds the merge back, which
    /// the merge box then says.
    pub(super) fn merge_once_ready(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.merge_when_ready != Some(number) {
            return;
        }
        self.merge_when_ready = None;
        if self.selected != Some(number) {
            return;
        }
        let note = match self.merge_readiness(number) {
            Some(readiness) if readiness.merge_queue.is_some() => {
                Some(if readiness.merge_queue.as_ref().is_some_and(|q| q.train) {
                    "This branch merges through its merge train: it wasn't merged. Add it to the train instead."
                } else {
                    "This branch merges through its merge queue: it wasn't merged. Add it to the queue instead."
                })
            }
            Some(readiness) if super::merge_blockers::blocks_merge(readiness) => {
                Some("It can't merge yet: it wasn't merged.")
            }
            _ => None,
        };
        match note {
            Some(note) => {
                self.action_error = Some((number, note.into()));
                cx.notify();
            }
            None => self.merge(cx),
        }
    }

    /// Merges the selected pull request on the provider, with the chosen
    /// method, then reloads the list.
    pub fn merge(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if item.pull.is_none() || item.state != ItemState::Open || self.merging.is_some() {
            return;
        }
        // Not before the host has said the base branch has no merge
        // queue, where a plain merge is refused: it is asked, and the
        // merge goes once it has said a plain one may.
        if self.merge_waits_for_host(&item) {
            self.merge_when_ready = Some(item.number);
            self.load_readiness(cx);
            cx.notify();
            return;
        }
        self.merge_when_ready = None;
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((item.number, error));
                cx.notify();
                return;
            }
        };
        let number = item.number;
        let options = self.merge_options(&item, cx);
        // A branch deleted on the host goes from here too, so Clean Up
        // Branches sees it gone.
        let prune = options.delete_branch == Some(true);
        self.merging = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .merge_pull_request(&api, &target.full_name, number, &options)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.merging = None;
                let (result, note) = match result {
                    Ok(note) => (Ok(()), note),
                    Err(error) => (Err(error), None),
                };
                this.after_merge(number, &result, cx);
                match result {
                    Ok(()) => {
                        // Merged, but something around it didn't happen,
                        // such as deleting the branch.
                        if let Some(note) = note {
                            this.action_error = Some((number, note.into()));
                        }
                        if let Some(item) = this.item_mut(number) {
                            item.state = ItemState::Merged;
                        }
                        // Its timeline says who merged it; the badges
                        // follow the fetch below.
                        this.reread_events(number, cx);
                        this.fetch_reviewer_states(number, cx);
                        // Fetch so the merge shows in History.
                        let remote = target.remote.clone();
                        this.model.update(cx, |model, cx| {
                            model.run_network(
                                format!("Fetch {remote}"),
                                move |repository, progress, cancel| {
                                    repository.fetch(
                                        Some(&remote),
                                        prune,
                                        Some(progress),
                                        Some(cancel),
                                    )
                                },
                                cx,
                            );
                        });
                    }
                    Err(error) => {
                        // Refused: what stands in the way may have changed.
                        this.refresh_readiness(number, cx);
                        this.action_error = Some((number, error.to_string().into()));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

/// Why a pull request can't merge cleanly: the files that conflict with
/// its base.
pub(super) fn conflict_note(conflicts: &[String], base: &str) -> String {
    match conflicts {
        [] => String::new(),
        [one] => format!("{one} conflicts with {base}"),
        [first, rest @ ..] => format!(
            "{first} and {} more {} conflict with {base}",
            rest.len(),
            if rest.len() == 1 { "file" } else { "files" }
        ),
    }
}

/// How far a pull request's branch is behind its base.
pub(super) fn behind_note(behind: u32, base: &str) -> String {
    let commits = if behind == 1 { "commit" } else { "commits" };
    format!("This branch is {behind} {commits} behind {base}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_merge_would_meet() {
        assert_eq!(
            conflict_note(&["a.rs".into()], "main"),
            "a.rs conflicts with main"
        );
        assert_eq!(
            conflict_note(&["a.rs".into(), "b.rs".into(), "c.rs".into()], "main"),
            "a.rs and 2 more files conflict with main"
        );
        assert_eq!(
            behind_note(1, "main"),
            "This branch is 1 commit behind main."
        );
        assert_eq!(
            behind_note(3, "dev"),
            "This branch is 3 commits behind dev."
        );
    }
}
