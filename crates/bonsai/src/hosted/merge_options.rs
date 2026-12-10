//! What a merge is sent besides its method: the commit's title and
//! message, deleting the branch, and the head commit it is for. Also
//! retargeting a pull request onto another base, and cleaning up after the
//! checked-out branch merges.

use bonsai_git::Head;
use bonsai_providers::{Error, ItemEdit, ItemKind, MergeMethod, MergeOptions, ProviderKind};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    SharedString, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use super::{Availability, Commits, HostedEvent, HostedView, Item, PullInfo};
use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant},
    checkbox::Checkbox,
    input::{Input, InputState},
    menu::MenuItem,
    textarea::{Textarea, TextareaState},
    theme::UiTheme,
};

/// What a pull request's host does with its branch when it merges, by
/// its own setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BranchSetting {
    /// Whether it deletes it; `None` when the host doesn't say.
    pub deletes: Option<bool>,
    /// Whether a merge that asks to keep it keeps it: GitHub's repository
    /// setting deletes it whatever the merge asks.
    pub keeps_when_asked: bool,
}

/// What a merge asks of the branch of a pull request whose Delete branch
/// is `ticked`: nothing for a fork's, whose author may have chosen on the
/// host (and whose box isn't shown), or while the pull request isn't read
/// yet; else what the box says.
fn delete_choice(pull: Option<&PullInfo>, ticked: bool) -> Option<bool> {
    pull.filter(|p| p.head_fork.is_none()).map(|_| ticked)
}

/// The most branches the base menu lists.
const MAX_BASES: usize = 40;

/// The commit message being written for a pull request's merge.
pub struct MergeMessage {
    pub number: u64,
    /// The method the fields were filled for, so switching method can
    /// refill fields that weren't touched.
    pub method: MergeMethod,
    pub title: Entity<InputState>,
    pub body: Entity<TextareaState>,
}

/// The local branch a pull request was merged from, still checked out
/// here, so the merge box can offer to switch away and clean up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedHere {
    pub number: u64,
    pub branch: String,
    pub base: String,
}

/// The commit title a host would write for a merge with `method`.
#[must_use]
pub fn default_title(
    kind: ProviderKind,
    method: MergeMethod,
    item: &Item,
    head_owner: &str,
) -> String {
    let Some(pull) = item.pull.as_ref() else {
        return item.title.clone();
    };
    let reference = match kind {
        ProviderKind::GitLab => format!("!{}", item.number),
        _ => format!("#{}", item.number),
    };
    match (method, kind) {
        // Azure DevOps and Bitbucket write the same title however it
        // merges.
        (_, ProviderKind::AzureDevOps) => {
            format!("Merged PR {}: {}", item.number, item.title.trim())
        }
        (_, ProviderKind::Bitbucket) => {
            format!("Merged in {} (pull request {reference})", pull.head)
        }
        (MergeMethod::Squash, _) => format!("{} ({reference})", item.title.trim()),
        // A fork that is gone has no owner to name: the branch alone.
        (_, ProviderKind::GitHub) if head_owner.is_empty() => {
            format!("Merge pull request {reference} from {}", pull.head)
        }
        (_, ProviderKind::GitHub) => format!(
            "Merge pull request {reference} from {head_owner}/{}",
            pull.head
        ),
        (_, ProviderKind::Gitea) => format!(
            "Merge pull request '{}' ({reference}) from {} into {}",
            item.title.trim(),
            pull.head_label(),
            pull.base
        ),
        _ => format!("Merge branch '{}' into '{}'", pull.head, pull.base),
    }
}

/// The rest of the message: for a squash, the commits it folds together
/// (or the description, before they're loaded); for a merge commit, what
/// the host writes under its title, which is mostly the pull request's.
#[must_use]
pub fn default_body(
    kind: ProviderKind,
    method: MergeMethod,
    item: &Item,
    commits: Option<&Commits>,
) -> String {
    let folded = match commits {
        Some(Commits::Loaded(commits)) if commits.len() > 1 => Some(
            commits
                .iter()
                .map(|c| format!("* {}", c.title))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    };
    let title = item.title.trim().to_owned();
    match (method, kind) {
        (MergeMethod::Rebase, _) => String::new(),
        // Under "Merged PR 12: Title" goes the description.
        (_, ProviderKind::AzureDevOps) => item.body.trim().to_owned(),
        // Under "Merged in branch (pull request #12)" goes the title,
        // and for a squash the commits.
        (MergeMethod::Squash, ProviderKind::Bitbucket) => match folded {
            Some(folded) => format!("{title}\n\n{folded}"),
            None => title,
        },
        (MergeMethod::Squash, _) => folded.unwrap_or_else(|| item.body.trim().to_owned()),
        (MergeMethod::Merge, ProviderKind::Gitea) if !item.web_url.is_empty() => {
            format!("Reviewed-on: {}", item.web_url)
        }
        (MergeMethod::Merge, ProviderKind::Gitea) => String::new(),
        (MergeMethod::Merge, _) => title,
    }
}

/// The base branches a pull request can be moved onto: the remote's
/// branches, the usual main branches first, leaving out its own head and
/// `HEAD`.
#[must_use]
pub fn base_choices(remote_branches: &[(String, String)], remote: &str, head: &str) -> Vec<String> {
    let mut names: Vec<String> = remote_branches
        .iter()
        .filter(|(r, name)| r == remote && name != "HEAD" && name != head)
        .map(|(_, name)| name.clone())
        .collect();
    names.sort_by_key(|name| {
        let rank = ["main", "master", "trunk", "develop"]
            .iter()
            .position(|m| m == name)
            .unwrap_or(usize::MAX);
        (rank, name.to_lowercase())
    });
    names.dedup();
    names.truncate(MAX_BASES);
    names
}

impl HostedView {
    /// Who owns the head branch: the fork's owner, or the repository's.
    /// Nobody for a fork that is gone.
    fn head_owner(&self, item: &Item) -> String {
        let Some(pull) = item.pull.as_ref() else {
            return String::new();
        };
        let full = match (&self.availability, pull.known_fork()) {
            (_, Some(fork)) => fork.to_owned(),
            (_, None) if pull.head_fork.is_some() => String::new(),
            (Availability::Ready(target), None) => target.full_name.clone(),
            _ => String::new(),
        };
        full.split('/').next().unwrap_or_default().to_owned()
    }

    fn default_message(&self, item: &Item, method: MergeMethod) -> (String, String) {
        let kind = self.provider_kind().unwrap_or(ProviderKind::GitHub);
        (
            default_title(kind, method, item, &self.head_owner(item)),
            default_body(kind, method, item, self.commits.get(&item.number)),
        )
    }

    /// The commit message editor for the selected pull request, when it
    /// is open.
    #[must_use]
    pub fn merge_message(&self) -> Option<&MergeMessage> {
        self.merge_message
            .as_ref()
            .filter(|m| Some(m.number) == self.selected)
    }

    /// Opens the commit message editor, filled with what the host would
    /// write; closes it when it's open.
    pub fn toggle_merge_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.merge_message().is_some() {
            self.merge_message = None;
            cx.notify();
            return;
        }
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let method = self.merge_method;
        let (title_text, body_text) = self.default_message(&item, method);
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Commit title");
            input.set_value(title_text, window, cx);
            input
        });
        cx.observe(&title, |_, _, cx| cx.notify()).detach();
        let body = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .rows(4)
                .placeholder("Commit message");
            input.set_value(body_text, window, cx);
            input
        });
        cx.observe(&body, |_, _, cx| cx.notify()).detach();
        self.merge_message = Some(MergeMessage {
            number: item.number,
            method,
            title,
            body,
        });
        cx.notify();
    }

    /// After the method changes, fills the message again for it, unless
    /// it was edited.
    pub fn refill_merge_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let method = self.merge_method;
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let Some(message) = self.merge_message() else {
            return;
        };
        if message.method == method {
            return;
        }
        let old = self.default_message(&item, message.method);
        let title = message.title.clone();
        let body = message.body.clone();
        let untouched =
            title.read(cx).value() == old.0.as_str() && body.read(cx).value() == old.1.as_str();
        if untouched {
            let (title_text, body_text) = self.default_message(&item, method);
            title.update(cx, |input, cx| input.set_value(title_text, window, cx));
            body.update(cx, |input, cx| input.set_value(body_text, window, cx));
        }
        if let Some(message) = self.merge_message.as_mut() {
            message.method = method;
        }
        cx.notify();
    }

    /// Ticks or unticks Delete branch for the selected pull request.
    pub fn set_delete_branch(&mut self, delete: bool, cx: &mut Context<Self>) {
        self.delete_choice = self.selected.map(|number| (number, delete));
        cx.notify();
    }

    /// Whether Delete branch is ticked for pull request `number`: as
    /// someone ticked it, else as the host's own setting would do.
    #[must_use]
    pub fn deletes_branch(&self, number: u64) -> bool {
        match self.delete_choice {
            Some((n, delete)) if n == number => delete,
            _ => self
                .branch_settings
                .get(&number)
                .and_then(|s| s.deletes)
                .unwrap_or(false),
        }
    }

    /// What pull request `number`'s host does with its branch by its own
    /// setting, once read.
    #[must_use]
    pub fn branch_setting(&self, number: u64) -> Option<BranchSetting> {
        self.branch_settings.get(&number).copied()
    }

    /// Reads what the host does with pull request `number`'s branch by its
    /// own setting, so Delete branch starts there.
    pub(super) fn load_branch_setting(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.branch_settings.contains_key(&number) {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        let keeps_when_asked = provider.keeps_branch_when_asked();
        let repository_wide = provider.branch_setting_is_repository_wide();
        if repository_wide && let Some(setting) = self.repository_setting {
            self.branch_settings.insert(number, setting);
            return;
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            let read = provider
                .deletes_branch_on_merge(&api, &target.full_name, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                // Another repository is shown by now: its pull requests
                // share these numbers.
                if this.availability != Availability::Ready(target) {
                    return;
                }
                let answered = read.is_ok();
                let setting = BranchSetting {
                    deletes: read.ok().flatten(),
                    keeps_when_asked,
                };
                // Not an answer that failed, so it's asked again.
                if repository_wide && answered {
                    this.repository_setting = Some(setting);
                }
                this.branch_settings.insert(number, setting);
                cx.notify();
            });
        }));
    }

    /// What merging `item` sends: the chosen method, the head commit
    /// shown, whether to delete its branch (left to the pull request for
    /// a fork's, or while it isn't read yet), and the message when it was
    /// written here.
    pub(super) fn merge_options(&self, item: &Item, cx: &App) -> MergeOptions {
        let mut options = MergeOptions::new(self.merge_method);
        let pull = item.pull.as_ref();
        options.expected_head = pull.and_then(|p| p.head_sha.clone());
        options.delete_branch = delete_choice(pull, self.deletes_branch(item.number));
        if let Some(message) = self
            .merge_message
            .as_ref()
            .filter(|m| m.number == item.number && options.writes_commit())
        {
            let title = message.title.read(cx).value().trim().to_owned();
            options.title = (!title.is_empty()).then_some(title);
            options.message = Some(message.body.read(cx).value().trim().to_owned());
        }
        options
    }

    /// After a merge: a branch moved on means what's shown is stale, so the
    /// pull request is read again; one that merged while checked out here
    /// can be switched away from and cleaned up.
    pub(super) fn after_merge(
        &mut self,
        number: u64,
        result: &Result<(), Error>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                self.merge_message = None;
                self.merged_here = self.checked_out_head(number, cx);
            }
            Err(Error::HeadMoved) => self.refresh_pull(number, cx),
            Err(_) => {}
        }
    }

    /// The local branch `number` merged from, when it is checked out here.
    fn checked_out_head(&self, number: u64, cx: &App) -> Option<MergedHere> {
        let item = self.items.iter().find(|i| i.number == number)?;
        let pull = item.pull.as_ref().filter(|p| p.head_fork.is_none())?;
        let snapshot = self.model.read(cx).snapshot()?;
        match &snapshot.head {
            Head::Branch { name, .. } if *name == pull.head && pull.head != pull.base => {
                Some(MergedHere {
                    number,
                    branch: name.clone(),
                    base: pull.base.clone(),
                })
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn merged_here(&self) -> Option<&MergedHere> {
        self.merged_here
            .as_ref()
            .filter(|m| Some(m.number) == self.selected)
    }

    /// Switches from the merged branch to its base, then opens Clean Up
    /// Branches, where the merged branch can go.
    pub fn switch_and_clean_up(&mut self, cx: &mut Context<Self>) {
        let Some(merged) = self.merged_here().cloned() else {
            return;
        };
        let Availability::Ready(target) = self.availability.clone() else {
            return;
        };
        let has_local = self
            .model
            .read(cx)
            .snapshot()
            .is_some_and(|s| s.branches.iter().any(|b| b.name == merged.base));
        let name: SharedString = format!("Switch to {}", merged.base).into();
        self.clean_up_after = Some(name.clone());
        self.merged_here = None;
        let base = merged.base.clone();
        let remote = target.remote.clone();
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    if has_local {
                        repository.checkout_branch(&base)
                    } else {
                        repository.checkout_remote_branch(&remote, &base, &base)
                    }
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Called when an operation finishes: opens Clean Up Branches once
    /// the switch it waited for is done.
    pub(super) fn operation_finished(&mut self, name: &str, failed: bool, cx: &mut Context<Self>) {
        if self.clean_up_after.as_deref() == Some(name) {
            self.clean_up_after = None;
            if !failed {
                cx.emit(HostedEvent::CleanUpBranches);
            }
        }
    }

    /// Reads pull request `number` again, for its head and base.
    pub(super) fn refresh_pull(&mut self, number: u64, cx: &mut Context<Self>) {
        self.reread_pull(number, true, cx);
    }

    /// Reads pull request `number` again, and then what stands before its
    /// merge when `readiness` (when that's asked about already, it isn't
    /// asked twice).
    pub(super) fn reread_pull(&mut self, number: u64, readiness: bool, cx: &mut Context<Self>) {
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let Ok(pull) = provider.pull_request(&api, &target.full_name, number).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(item) = this.item_mut(number) {
                    *item = Item::from(pull);
                }
                // Its commits may have changed with its head.
                this.commits.remove(&number);
                if readiness {
                    this.refresh_readiness(number, cx);
                }
                cx.notify();
            });
        }));
    }

    /// The branches the selected pull request can be moved onto.
    #[must_use]
    pub fn base_choices(&self, cx: &App) -> Vec<String> {
        let Availability::Ready(target) = &self.availability else {
            return Vec::new();
        };
        let Some(pull) = self.selected().and_then(|i| i.pull.as_ref()) else {
            return Vec::new();
        };
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return Vec::new();
        };
        let branches: Vec<(String, String)> = snapshot
            .remote_branches
            .iter()
            .map(|b| (b.remote.clone(), b.name.clone()))
            .collect();
        // A fork's head isn't one of this remote's branches.
        let head = if pull.head_fork.is_some() {
            ""
        } else {
            pull.head.as_str()
        };
        let mut choices = base_choices(&branches, &target.remote, head);
        if !choices.contains(&pull.base) {
            choices.insert(0, pull.base.clone());
        }
        choices
    }

    pub(super) fn update_base_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let Some(pull) = item.pull.as_ref() else {
            return;
        };
        let current = pull.base.clone();
        let choices = self.base_choices(cx);
        let key = (item.number, current.clone(), choices.clone());
        if self.base_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.base_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let mut items = vec![MenuItem::label("hosted.base.heading", "Merge Into")];
        if choices.len() <= 1 {
            items.push(MenuItem::label(
                "hosted.base.none",
                "Fetch to list the remote's branches.",
            ));
        }
        for (index, name) in choices.into_iter().enumerate() {
            let this = this.clone();
            let checked = name == current;
            items.push(
                MenuItem::new(("hosted.base.choice", index), name.clone())
                    .checked(checked)
                    .on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.set_base(name.clone(), cx));
                    }),
            );
        }
        self.base_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Moves the selected pull request onto `base`.
    pub fn set_base(&mut self, base: String, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if item.pull.as_ref().is_none_or(|p| p.base == base) || self.setting_base.is_some() {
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
        let edit = ItemEdit {
            base: Some(base.clone()),
            ..ItemEdit::default()
        };
        self.setting_base = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .edit_item(
                    &api,
                    &target.full_name,
                    ItemKind::PullRequest,
                    number,
                    &edit,
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.setting_base = None;
                match result {
                    Ok(()) => {
                        if let Some(pull) = this.item_mut(number).and_then(|i| i.pull.as_mut()) {
                            pull.base = base;
                        }
                        this.reread_events(number, cx);
                        // Another base: other rules, checks and commits.
                        this.merge_preview = None;
                        this.refresh_pull(number, cx);
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't change the base: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Why the last action on item `number` failed, if it did.
    #[must_use]
    pub fn action_error(&self, number: u64) -> Option<&str> {
        self.action_error
            .as_ref()
            .filter(|(n, _)| *n == number)
            .map(|(_, error)| error.as_ref())
    }

    /// Stops saying why the last action failed.
    pub fn dismiss_action_error(&mut self, cx: &mut Context<Self>) {
        self.action_error = None;
        cx.notify();
    }

    /// Whether the selected pull request's base is being changed.
    #[must_use]
    pub fn setting_base(&self) -> bool {
        self.selected.is_some() && self.setting_base == self.selected
    }
}

/// The merge box's second row: the commit message, when it's being
/// written, and deleting the branch.
pub fn render(view: &Entity<HostedView>, item: &Item, cx: &App) -> AnyElement {
    let this = view.read(cx);
    let c = &UiTheme::read(cx).colors;
    let fork = item.pull.as_ref().is_some_and(|p| p.head_fork.is_some());
    let writes_commit = this.merge_method != MergeMethod::Rebase;
    let message = this.merge_message().filter(|_| writes_commit);
    let delete = this.deletes_branch(item.number);
    // GitHub's repository setting deletes the branch whatever the merge
    // asks; say so beside an unticked box.
    let deleted_anyway = this
        .branch_setting(item.number)
        .filter(|s| !s.keeps_when_asked && !delete)
        .map(|s| match s.deletes {
            Some(true) => {
                "This repository deletes branches after merging, so GitHub still deletes it."
            }
            Some(false) => "",
            None => "GitHub still deletes it if the repository deletes branches after merging.",
        })
        .filter(|note| !note.is_empty());
    let head = item.pull.as_ref().map_or_default(|p| p.head.clone());
    let on_delete = view.clone();
    let on_message = view.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .when_some(message, |this, message| {
            this.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(Input::new(&message.title).aria_label("Commit title"))
                    .child(Textarea::new(&message.body).aria_label("Commit message")),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(12.))
                .when(!fork, |row| {
                    row.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Checkbox::new("hosted.merge.delete-branch")
                                    .checked(delete)
                                    .aria_label(SharedString::from(format!(
                                        "Delete {head} after merging"
                                    )))
                                    .on_change(move |checked: &bool, _, cx| {
                                        let checked = *checked;
                                        on_delete.update(cx, |this, cx| {
                                            this.set_delete_branch(checked, cx);
                                        });
                                    }),
                            )
                            .child(div().text_xs().child("Delete branch"))
                            .when_some(deleted_anyway, |row, note| {
                                row.child(
                                    div().text_xs().text_color(c.muted_foreground).child(note),
                                )
                            }),
                    )
                })
                .when(writes_commit, |row| {
                    row.child(
                        Button::new("hosted.merge.message")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Pencil)
                                    .size(px(12.))
                                    .text_color(c.muted_foreground),
                            )
                            .label(if message.is_some() {
                                "Use Default Message"
                            } else {
                                "Edit Commit Message"
                            })
                            .on_click(move |_, window, cx| {
                                on_message
                                    .update(cx, |this, cx| this.toggle_merge_message(window, cx));
                            }),
                    )
                }),
        )
        .into_any_element()
}

/// The note under a merged pull request whose branch is checked out here.
pub fn render_merged_here(view: &Entity<HostedView>, item: &Item, cx: &App) -> Option<AnyElement> {
    let this = view.read(cx);
    let merged = this
        .merged_here()
        .filter(|m| m.number == item.number)?
        .clone();
    let c = &UiTheme::read(cx).colors;
    let on_clean = view.clone();
    Some(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(c.border)
            .child(
                lucide(LucideIcon::GitBranch)
                    .size(px(16.))
                    .text_color(c.success),
            )
            .child(div().flex_1().min_w(px(200.)).text_sm().child(format!(
                "{} is merged, and still checked out here.",
                merged.branch
            )))
            .child(
                Button::new("hosted.merged.clean-up")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label(format!("Switch to {} and Clean Up…", merged.base))
                    .on_click(move |_, _, cx| {
                        on_clean.update(cx, HostedView::switch_and_clean_up);
                    }),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{MergeMethod, Person, ProviderKind, PullCommit};

    use super::{base_choices, default_body, default_title, delete_choice};
    use crate::hosted::{Commits, Item, PullInfo};

    fn item() -> Item {
        Item {
            number: 12,
            title: "Faster engine ".into(),
            body: "It's faster.".into(),
            author: Person {
                username: "ada".into(),
                display_name: None,
                avatar_url: None,
            },
            state: bonsai_providers::ItemState::Open,
            labels: Vec::new(),
            assignees: Vec::new(),
            milestone: None,
            comments: None,
            created_at: String::new(),
            updated_at: String::new(),
            web_url: String::new(),
            pull: Some(PullInfo {
                head: "fast".into(),
                head_fork: None,
                head_sha: Some("abc".into()),
                base: "main".into(),
                auto_merge: false,
                reviewers: Vec::new(),
            }),
            not_planned: false,
            kinds: Vec::new(),
        }
    }

    #[test]
    fn fills_the_commit_message_as_the_host_would() {
        let item = item();
        assert_eq!(
            default_title(ProviderKind::GitHub, MergeMethod::Squash, &item, "ada"),
            "Faster engine (#12)"
        );
        assert_eq!(
            default_title(ProviderKind::GitLab, MergeMethod::Squash, &item, "ada"),
            "Faster engine (!12)"
        );
        assert_eq!(
            default_title(ProviderKind::GitHub, MergeMethod::Merge, &item, "ada"),
            "Merge pull request #12 from ada/fast"
        );
        assert_eq!(
            default_title(ProviderKind::GitLab, MergeMethod::Merge, &item, "ada"),
            "Merge branch 'fast' into 'main'"
        );
        assert_eq!(
            default_title(ProviderKind::Gitea, MergeMethod::Merge, &item, "ada"),
            "Merge pull request 'Faster engine' (#12) from fast into main"
        );
        assert_eq!(
            default_title(ProviderKind::Gitea, MergeMethod::Squash, &item, "ada"),
            "Faster engine (#12)"
        );
        for method in [MergeMethod::Merge, MergeMethod::Squash] {
            assert_eq!(
                default_title(ProviderKind::Bitbucket, method, &item, "ada"),
                "Merged in fast (pull request #12)"
            );
            assert_eq!(
                default_title(ProviderKind::AzureDevOps, method, &item, "ada"),
                "Merged PR 12: Faster engine"
            );
            assert_eq!(
                default_body(ProviderKind::AzureDevOps, method, &item, None),
                "It's faster."
            );
            assert_eq!(
                default_body(ProviderKind::Bitbucket, method, &item, None),
                "Faster engine"
            );
        }
        assert_eq!(
            default_body(ProviderKind::GitHub, MergeMethod::Merge, &item, None),
            "Faster engine"
        );
        assert_eq!(
            default_body(ProviderKind::GitHub, MergeMethod::Squash, &item, None),
            "It's faster."
        );
        let commit = |title: &str| PullCommit {
            sha: String::new(),
            title: title.into(),
            author: String::new(),
            created_at: String::new(),
            web_url: None,
        };
        let commits = Commits::Loaded(vec![commit("Cache"), commit("Inline")]);
        assert_eq!(
            default_body(
                ProviderKind::GitHub,
                MergeMethod::Squash,
                &item,
                Some(&commits)
            ),
            "* Cache\n* Inline"
        );
    }

    #[test]
    fn names_a_gone_forks_branch_alone() {
        let mut item = item();
        let pull = item.pull.as_mut().unwrap();
        pull.head_fork = Some(bonsai_providers::UNKNOWN_FORK.into());
        assert_eq!(pull.head_label(), "fast");
        assert_eq!(
            default_title(ProviderKind::Gitea, MergeMethod::Merge, &item, ""),
            "Merge pull request 'Faster engine' (#12) from fast into main"
        );
        assert_eq!(
            default_title(ProviderKind::GitHub, MergeMethod::Merge, &item, ""),
            "Merge pull request #12 from fast"
        );
        // A fork the host named is named.
        item.pull.as_mut().unwrap().head_fork = Some("grace/engine".into());
        assert_eq!(
            default_title(ProviderKind::Gitea, MergeMethod::Merge, &item, "grace"),
            "Merge pull request 'Faster engine' (#12) from grace/engine:fast into main"
        );
    }

    #[test]
    fn leaves_a_forks_branch_to_its_pull_request() {
        let item = item();
        let own = item.pull.as_ref();
        assert_eq!(delete_choice(own, true), Some(true));
        // Unticked is sent too, so the host's own setting doesn't decide.
        assert_eq!(delete_choice(own, false), Some(false));
        let mut fork = item.pull.clone().unwrap();
        fork.head_fork = Some("grace/engine".into());
        // Neither deleted nor kept: the fork author's choice stands.
        assert_eq!(delete_choice(Some(&fork), true), None);
        assert_eq!(delete_choice(Some(&fork), false), None);
        assert_eq!(delete_choice(None, true), None);
    }

    #[test]
    fn offers_the_remotes_branches_as_bases_main_first() {
        let branches: Vec<(String, String)> = [
            ("origin", "feature"),
            ("origin", "HEAD"),
            ("origin", "develop"),
            ("upstream", "other"),
            ("origin", "main"),
            ("origin", "fast"),
        ]
        .into_iter()
        .map(|(r, n)| (r.to_owned(), n.to_owned()))
        .collect();
        assert_eq!(
            base_choices(&branches, "origin", "fast"),
            ["main", "develop", "feature"]
        );
    }
}
