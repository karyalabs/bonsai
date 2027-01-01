//! The daily loop's own buttons as commands: what Changes, the sidebar and
//! the merge banner offer, from the keyboard, the menu bar and the palette.

use bonsai_git::{Head, OperationAction, Snapshot};
use gpui_kit::{Context, Window};

use super::{Section, Workspace};
use crate::{changes::ChangesView, commands, refs::RefDialog, ui::toast::Notice};

use super::branch_picker::BranchPurpose;

/// Each operation command, with what it does.
const OPERATIONS: [(&str, OperationAction); 3] = [
    ("repository.continue", OperationAction::Continue),
    ("repository.skip", OperationAction::Skip),
    ("repository.abort", OperationAction::Abort),
];

/// The operation commands the palette leaves out: all of them unless a
/// merge, rebase or pick is in progress, and those that can't be used now.
pub(super) fn hidden_operations(
    changes: &ChangesView,
    cx: &gpui_kit::App,
) -> impl Iterator<Item = &'static str> {
    OPERATIONS
        .into_iter()
        .filter(|(_, action)| !changes.can_resolve(*action, cx))
        .map(|(id, _)| id)
}

impl Workspace {
    /// A note that a command had nothing to do, rather than silence.
    pub(super) fn say_nothing_to_do(&self, text: &'static str, cx: &mut Context<Self>) {
        self.toasts.update(cx, |toasts, cx| {
            toasts.push("workspace.nothing-to-do", Notice::new(text), cx);
        });
    }

    /// ⌘F: the box that searches what's on screen.
    pub(super) fn on_find(
        &mut self,
        _: &commands::Find,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Not from a dialog over the view, such as the command palette.
        if window
            .context_stack()
            .iter()
            .any(|c| c.contains("GpuicnDismiss"))
        {
            cx.propagate();
            return;
        }
        if let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) {
            match self.section {
                Section::Changes => {
                    let changes = tab.changes.clone();
                    return changes.update(cx, |view, cx| view.focus_search(window, cx));
                }
                Section::History => {
                    let history = tab.history.clone();
                    return history.update(cx, |view, cx| view.focus_search(window, cx));
                }
                Section::Files => {
                    let files = tab.files.clone();
                    return files.update(cx, |view, cx| view.focus_search(window, cx));
                }
                Section::PullRequests | Section::Issues => {
                    if let Some(view) = self.hosted_view() {
                        return view.update(cx, |view, cx| view.focus_search(window, cx));
                    }
                }
                Section::Runs => {
                    if let Some(runs) = self.runs_view()
                        && runs.update(cx, |runs, cx| runs.find_in_log(window, cx))
                    {
                        return;
                    }
                }
                _ => {}
            }
        }
        self.say_nothing_to_do("There's no search on this screen", cx);
    }

    /// The active repository's Changes, shown.
    fn show_active_changes(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Entity<ChangesView>> {
        if self.welcome {
            return None;
        }
        let changes = self.tabs.get(self.active)?.changes.clone();
        self.set_section(Section::Changes, cx);
        Some(changes)
    }

    pub(super) fn on_stage_all(
        &mut self,
        _: &commands::StageAll,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(changes) = self.show_active_changes(cx)
            && !changes.update(cx, ChangesView::stage_listed)
        {
            self.say_nothing_to_do("Nothing to stage", cx);
        }
    }

    pub(super) fn on_unstage_all(
        &mut self,
        _: &commands::UnstageAll,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(changes) = self.show_active_changes(cx) else {
            return;
        };
        let staged = self
            .active_snapshot(cx)
            .is_some_and(|s| s.changes.iter().any(bonsai_git::Change::is_staged));
        if staged {
            changes.update(cx, ChangesView::unstage_all);
        } else {
            self.say_nothing_to_do("Nothing is staged", cx);
        }
    }

    pub(super) fn on_discard_all(
        &mut self,
        _: &commands::DiscardAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(changes) = self.show_active_changes(cx)
            && !changes.update(cx, |changes, cx| changes.ask_discard_listed(window, cx))
        {
            self.say_nothing_to_do("Nothing to discard", cx);
        }
    }

    pub(super) fn on_amend(
        &mut self,
        _: &commands::AmendLastCommit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .active_snapshot(cx)
            .is_none_or(|s| matches!(s.head, Head::Branch { oid: None, .. }))
        {
            if !self.welcome {
                self.say_nothing_to_do("There's no commit to amend yet", cx);
            }
            return;
        }
        if let Some(changes) = self.show_active_changes(cx) {
            let composer = changes.update(cx, |changes, cx| changes.ensure_composer(window, cx));
            composer.update(cx, |composer, cx| composer.set_amend(true, window, cx));
        }
    }

    pub(super) fn on_merge_branch(
        &mut self,
        _: &commands::MergeBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_branch_picker(BranchPurpose::Merge, window, cx);
    }

    pub(super) fn on_rebase_branch(
        &mut self,
        _: &commands::RebaseBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_branch_picker(BranchPurpose::Rebase, window, cx);
    }

    pub(super) fn on_new_tag(
        &mut self,
        _: &commands::NewTag,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(refs) = self.active_refs() {
            refs.update(cx, |refs, cx| {
                refs.show(RefDialog::CreateTag { target: None }, cx);
            });
        }
    }

    pub(super) fn on_add_remote(
        &mut self,
        _: &commands::AddRemote,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(refs) = self.active_refs() {
            refs.update(cx, |refs, cx| refs.show(RefDialog::AddRemote, cx));
        }
    }

    pub(super) fn on_apply_latest_stash(
        &mut self,
        _: &commands::ApplyLatestStash,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(refs) = self.active_refs() else {
            return;
        };
        let latest = self
            .active_snapshot(cx)
            .and_then(|s| s.stashes.iter().min_by_key(|stash| stash.index))
            .cloned();
        match latest {
            Some(stash) => refs.update(cx, |refs, cx| refs.apply_stash(&stash, true, cx)),
            None => self.say_nothing_to_do("There are no stashes", cx),
        }
    }

    fn resolve_operation(&mut self, action: OperationAction, cx: &mut Context<Self>) {
        let Some(changes) = self.show_active_changes(cx) else {
            return;
        };
        if changes.read(cx).can_resolve(action, cx) {
            changes.update(cx, |changes, cx| changes.resolve_operation(action, cx));
        } else if self
            .active_snapshot(cx)
            .is_some_and(|s| s.operation.is_some())
        {
            self.say_nothing_to_do("That can't be done yet. Changes says what's left", cx);
        } else {
            self.say_nothing_to_do("No merge or rebase is in progress", cx);
        }
    }

    pub(super) fn on_continue_operation(
        &mut self,
        _: &commands::ContinueOperation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_operation(OperationAction::Continue, cx);
    }

    pub(super) fn on_skip_operation(
        &mut self,
        _: &commands::SkipOperation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_operation(OperationAction::Skip, cx);
    }

    pub(super) fn on_abort_operation(
        &mut self,
        _: &commands::AbortOperation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_operation(OperationAction::Abort, cx);
    }

    fn active_snapshot<'a>(&self, cx: &'a gpui_kit::App) -> Option<&'a Snapshot> {
        self.active_model()
            .filter(|_| !self.welcome)?
            .read(cx)
            .snapshot()
    }
}
