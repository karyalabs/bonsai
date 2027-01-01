//! Switch Branch (⌘B): a searchable list of local and remote branches,
//! opened from the title bar's branch button. Merge and Rebase pick from
//! the same branches.

use std::fmt::Write as _;

use bonsai_git::{Head, Snapshot};
use gpui_icons::LucideIcon;
use gpui_kit::{AppContext as _, Context, Entity, IntoElement, Window};

use super::Workspace;
use crate::{
    commands,
    refs::{Checkout, RefDialog},
    repository::RepositoryModel,
    ui::{
        command::{CommandEvent, CommandItem, CommandState, command_dialog_popup},
        dialog::dialog_with,
        toast::Notice,
    },
};

const NEW_BRANCH: &str = "new-branch";

/// What the picked branch is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchPurpose {
    Switch,
    /// Merged into the current branch.
    Merge,
    /// What the current branch is rebased onto.
    Rebase,
}

/// What a picked row does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchChoice {
    Switch(Checkout),
    NewBranch,
}

/// How many recently used branches lead the list.
const RECENT: usize = 5;

/// The local branches in `recent` (newest first, as
/// `Repository::recent_branches` gives them) that still exist, leaving out
/// the current one and any checked out in another worktree.
#[must_use]
pub fn recent_local<'a>(snapshot: &'a Snapshot, recent: &[String]) -> Vec<&'a str> {
    recent
        .iter()
        .filter_map(|name| {
            snapshot
                .branches
                .iter()
                .find(|b| &b.name == name && !b.is_head)
                .filter(|b| {
                    !snapshot
                        .worktrees
                        .iter()
                        .any(|w| !w.main && w.branch.as_deref() == Some(b.name.as_str()))
                })
                .map(|b| b.name.as_str())
        })
        .collect()
}

/// The rows for `snapshot`: New Branch, the branches used most recently,
/// the other local branches (current first), then remote branches that
/// have no local branch of the same name.
#[must_use]
pub fn branch_items(snapshot: &Snapshot, recent: &[String]) -> Vec<CommandItem> {
    let mut items = vec![
        CommandItem::new(NEW_BRANCH, "New Branch…")
            .icon(LucideIcon::GitBranchPlus)
            .group("Actions")
            .shortcut("secondary-shift-b"),
    ];
    let recent: Vec<&str> = recent_local(snapshot, recent)
        .into_iter()
        .take(RECENT)
        .collect();
    let mut local: Vec<_> = snapshot.branches.iter().collect();
    // Recent ones first, in the order they were used, then the rest.
    local.sort_by_key(|b| {
        let used = recent.iter().position(|name| *name == b.name);
        (used.is_none(), used, !b.is_head, b.name.clone())
    });
    for branch in local {
        let used = recent.iter().position(|name| *name == branch.name);
        let mut description = Vec::new();
        if branch.is_head {
            description.push("current".to_owned());
        }
        if let Some(about) = snapshot
            .descriptions
            .get(&branch.name)
            .and_then(|d| d.lines().next())
        {
            description.push(about.to_owned());
        }
        if let Some(up) = &branch.upstream {
            if up.gone {
                description.push(format!("{} is gone", up.name));
            } else {
                let mut sync = up.name.clone();
                if up.ahead > 0 {
                    let _ = write!(sync, " ↑{}", up.ahead);
                }
                if up.behind > 0 {
                    let _ = write!(sync, " ↓{}", up.behind);
                }
                description.push(sync);
            }
        }
        let mut item = CommandItem::new(format!("local:{}", branch.name), branch.name.clone())
            .icon(if branch.is_head {
                LucideIcon::Check
            } else {
                LucideIcon::GitBranch
            })
            .group(if used.is_some() { "Recent" } else { "Branches" })
            .description(description.join(" · "))
            .disabled(branch.is_head);
        if used == Some(0) {
            item = item.shortcut("secondary-alt-b");
        }
        items.push(item);
    }
    for remote in &snapshot.remote_branches {
        if remote.name == "HEAD" || snapshot.branches.iter().any(|b| b.name == remote.name) {
            continue;
        }
        let full = format!("{}/{}", remote.remote, remote.name);
        items.push(
            CommandItem::new(
                format!("remote:{}\u{1f}{}", remote.remote, remote.name),
                full,
            )
            .icon(LucideIcon::Cloud)
            .group("Remote Branches")
            .description(format!("Creates {} tracking it", remote.name)),
        );
    }
    items
}

/// The branches to merge or rebase onto: every one but the current, local
/// first. A row's value is the revision.
#[must_use]
pub fn revision_items(snapshot: &Snapshot) -> Vec<CommandItem> {
    let local = snapshot.branches.iter().filter(|b| !b.is_head).map(|b| {
        CommandItem::new(branch_revision(snapshot, &b.name), b.name.clone())
            .icon(LucideIcon::GitBranch)
            .group("Branches")
    });
    let remote = snapshot
        .remote_branches
        .iter()
        .filter(|b| b.name != "HEAD")
        .map(|b| {
            let full = format!("{}/{}", b.remote, b.name);
            CommandItem::new(branch_revision(snapshot, &full), full)
                .icon(LucideIcon::Cloud)
                .group("Remote Branches")
        });
    local.chain(remote).collect()
}

/// Reads a row's value back.
#[must_use]
pub fn parse_choice(value: &str) -> Option<BranchChoice> {
    if value == NEW_BRANCH {
        return Some(BranchChoice::NewBranch);
    }
    if let Some(name) = value.strip_prefix("local:") {
        return Some(BranchChoice::Switch(Checkout::Branch(name.to_owned())));
    }
    let (remote, branch) = value.strip_prefix("remote:")?.split_once('\u{1f}')?;
    Some(BranchChoice::Switch(Checkout::Remote {
        remote: remote.to_owned(),
        branch: branch.to_owned(),
        local: branch.to_owned(),
    }))
}

/// What to call the branch `name` in a Git command. Git takes a tag of the
/// same name first, so then it's the branch's full name.
#[must_use]
pub fn branch_revision(snapshot: &Snapshot, name: &str) -> String {
    if !snapshot.tags.iter().any(|tag| tag.name == name) {
        return name.to_owned();
    }
    if snapshot.branches.iter().any(|b| b.name == name) {
        format!("refs/heads/{name}")
    } else {
        format!("refs/remotes/{name}")
    }
}

impl Workspace {
    /// Opens a branch picker for the active repository.
    pub fn show_branch_picker(
        &mut self,
        purpose: BranchPurpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) else {
            return;
        };
        let Some(snapshot) = tab.model.read(cx).snapshot() else {
            return;
        };
        let (items, placeholder) = match (purpose, &snapshot.head) {
            (BranchPurpose::Switch, _) => (
                branch_items(snapshot, &[]),
                "Switch to a branch…".to_owned(),
            ),
            (_, Head::Detached { .. }) => {
                self.say_nothing_to_do("Switch to a branch first", cx);
                return;
            }
            (_, Head::Branch { oid: None, .. }) => {
                self.say_nothing_to_do("This branch has no commits yet", cx);
                return;
            }
            (BranchPurpose::Merge, Head::Branch { name, .. }) => {
                (revision_items(snapshot), format!("Merge into {name}…"))
            }
            (BranchPurpose::Rebase, Head::Branch { name, .. }) => {
                (revision_items(snapshot), format!("Rebase {name} onto…"))
            }
        };
        if items.is_empty() {
            self.say_nothing_to_do("There's no other branch", cx);
            return;
        }
        let refs = tab.refs.clone();
        let model = tab.model.clone();
        let state = cx.new(|cx| {
            let mut state = CommandState::new(items, window, cx);
            state.set_placeholder(placeholder, window, cx);
            state
        });
        if purpose == BranchPurpose::Switch {
            Self::add_recent_branches(&model, &state, cx);
        }
        let handle = self.branch_handle.clone();
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this, _, event: &CommandEvent, window, cx| match event {
                CommandEvent::Confirm(value) => {
                    handle.close(window, cx);
                    this.branch_picker = None;
                    window.focus(&this.focus, cx);
                    cx.notify();
                    let revision = value.to_string();
                    match purpose {
                        BranchPurpose::Switch => {}
                        BranchPurpose::Merge => {
                            return refs.update(cx, |refs, cx| refs.review_merge(revision, cx));
                        }
                        BranchPurpose::Rebase => {
                            return refs.update(cx, |refs, cx| refs.review_rebase(revision, cx));
                        }
                    }
                    match parse_choice(value) {
                        Some(BranchChoice::Switch(target)) => {
                            refs.update(cx, |refs, cx| refs.checkout(target, cx));
                        }
                        Some(BranchChoice::NewBranch) => {
                            refs.update(cx, |refs, cx| {
                                refs.show(RefDialog::CreateBranch { start: None }, cx);
                            });
                        }
                        None => {}
                    }
                    cx.notify();
                }
                CommandEvent::Cancel => {
                    handle.close(window, cx);
                    this.branch_picker = None;
                    cx.notify();
                }
                CommandEvent::Query(_) => {}
            },
        );
        self.branch_picker = Some((state, subscription));
        self.branch_handle.open(window, cx);
        cx.notify();
    }

    /// Reads the reflog off the main thread; the recent branches join the
    /// picker's list when it's in.
    fn add_recent_branches(
        model: &Entity<RepositoryModel>,
        state: &Entity<CommandState>,
        cx: &mut Context<Self>,
    ) {
        let model = model.clone();
        let repository = model.read(cx).repository().clone();
        let recent = cx.background_spawn(async move { repository.recent_branches() });
        cx.spawn({
            let state = state.downgrade();
            async move |_, cx| {
                let Ok(recent) = recent.await else { return };
                cx.update(|cx| {
                    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
                        return;
                    };
                    if let Some(state) = state.upgrade() {
                        state.update(cx, |state, cx| {
                            state.set_items(branch_items(&snapshot, &recent), cx);
                        });
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn on_switch_branch(
        &mut self,
        _: &commands::SwitchBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_branch_picker(BranchPurpose::Switch, window, cx);
    }

    /// Switches to the most recently used other local branch that still
    /// exists, much like `git switch -` but skipping detached visits,
    /// deleted branches and ones checked out in another worktree.
    pub(super) fn on_switch_to_previous_branch(
        &mut self,
        _: &commands::SwitchToPreviousBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.branch_picker.take().is_some() {
            self.branch_handle.close(window, cx);
        }
        let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) else {
            return;
        };
        let refs = tab.refs.clone();
        let model = tab.model.clone();
        let repository = model.read(cx).repository().clone();
        let recent = cx.background_spawn(async move { repository.recent_branches() });
        cx.spawn(async move |this, cx| {
            let recent = recent.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                let previous = model.read(cx).snapshot().and_then(|snapshot| {
                    recent_local(snapshot, &recent)
                        .first()
                        .map(|n| (*n).to_owned())
                });
                match previous {
                    Some(name) => {
                        refs.update(cx, |refs, cx| refs.checkout(Checkout::Branch(name), cx));
                    }
                    None => this.toasts.update(cx, |toasts, cx| {
                        toasts.push(
                            "workspace.no-previous-branch",
                            Notice::new("No previous branch to switch to"),
                            cx,
                        );
                    }),
                }
            });
        })
        .detach();
    }

    pub(super) fn on_new_branch(
        &mut self,
        _: &commands::NewBranch,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) {
            tab.refs.update(cx, |refs, cx| {
                refs.show(RefDialog::CreateBranch { start: None }, cx);
            });
        }
    }

    pub(super) fn render_branch_picker(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.branch_picker.as_ref().map(|(state, _)| state.clone());
        let this = cx.entity().downgrade();
        dialog_with(
            "workspace.branches",
            &self.branch_handle,
            move |window, cx| {
                let state = state.expect("the picker is built before it opens");
                state.update(cx, |state, cx| state.focus_soon(window, cx));
                command_dialog_popup("workspace.branches.popup", &state, cx)
            },
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.branch_picker = None;
                cx.notify();
            });
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Branch, Oid, RemoteBranch, Tracking};

    use super::*;

    fn oid() -> Oid {
        Oid::new("a".repeat(40))
    }

    #[test]
    fn lists_current_first_and_remote_only_branches() {
        let snapshot = Snapshot {
            head: Head::Branch {
                name: "main".into(),
                oid: Some(oid()),
            },
            branches: vec![
                Branch {
                    name: "feature".into(),
                    oid: oid(),
                    is_head: false,
                    push: None,
                    upstream: None,
                },
                Branch {
                    name: "main".into(),
                    oid: oid(),
                    is_head: true,
                    push: None,
                    upstream: Some(Tracking {
                        name: "origin/main".into(),
                        gone: false,
                        ahead: 1,
                        behind: 2,
                    }),
                },
            ],
            remote_branches: vec![
                RemoteBranch {
                    remote: "origin".into(),
                    name: "main".into(),
                    oid: oid(),
                },
                RemoteBranch {
                    remote: "origin".into(),
                    name: "release/1.0".into(),
                    oid: oid(),
                },
            ],
            changes: Vec::new(),
            tags: Vec::new(),
            remotes: Vec::new(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            operation: None,
            resolved_conflicts: Vec::new(),
            descriptions: std::collections::BTreeMap::new(),
            push_default: None,
            remote_heads: std::collections::BTreeMap::new(),
            hidden: Vec::new(),
            skipped: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            edits: 0,
        };
        let recent = ["main", "feature", "deleted"].map(String::from);
        let items = branch_items(&snapshot, &recent);
        let values: Vec<&str> = items.iter().map(|i| i.value.as_ref()).collect();
        assert_eq!(values[1], "local:feature");
        assert_eq!(items[1].group.as_deref(), Some("Recent"));
        assert_eq!(values[2], "local:main");
        assert!(items[2].disabled, "the current branch can't be picked");
        assert_eq!(recent_local(&snapshot, &recent), ["feature"]);

        let items = branch_items(&snapshot, &[]);
        let values: Vec<&str> = items.iter().map(|i| i.value.as_ref()).collect();
        assert_eq!(
            values,
            [
                NEW_BRANCH,
                "local:main",
                "local:feature",
                "remote:origin\u{1f}release/1.0"
            ]
        );
        assert_eq!(
            parse_choice(values[3]),
            Some(BranchChoice::Switch(Checkout::Remote {
                remote: "origin".into(),
                branch: "release/1.0".into(),
                local: "release/1.0".into(),
            }))
        );
        assert_eq!(
            parse_choice("local:feature"),
            Some(BranchChoice::Switch(Checkout::Branch("feature".into())))
        );
    }
}
