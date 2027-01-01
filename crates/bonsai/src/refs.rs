//! Branches, remote branches, tags and stashes in the sidebar, with their
//! actions (CONTEXT.md: Branch, Tag, Stash).

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use bonsai_git::{
    Branch, CheckoutBlocker, DiffTarget, Head, Integration, MergeMode, NewWorktree, Oid, ResetMode,
    Snapshot, Stash, Submodule, SubmoduleState, Worktree, is_valid_ref_name, stash_diff,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::words::{canonical, expand_home};
use crate::{
    confirm::Confirm,
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        context_menu::context_menu,
        dialog::{DialogHandle, dialog, dialog_description, dialog_popup, dialog_title},
        input::{Input, InputEvent, InputState},
        menu::{MenuItem, MenuState},
        sidebar::{SidebarItem, sidebar_group_label},
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

/// A dialog the panel is showing or about to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefDialog {
    /// New branch at `start` (a revision; `None` is HEAD).
    CreateBranch {
        start: Option<String>,
    },
    /// A new branch at commit `start`, named from its `summary`, then New
    /// Pull Request for it.
    PullFromHere {
        start: String,
        summary: String,
    },
    RenameBranch {
        name: String,
    },
    /// What a branch is for (`branch.<name>.description`).
    DescribeBranch {
        name: String,
    },
    /// `unmerged` once Git refused a plain delete.
    DeleteBranch {
        name: String,
        unmerged: bool,
    },
    CreateTag {
        target: Option<String>,
    },
    /// A new message for commit `oid`, committed now as an `amend!` that
    /// Edit Commits folds in later. `message` is the commit's message now.
    RewordLater {
        oid: String,
        message: String,
    },
    DeleteTag {
        name: String,
    },
    /// Move or rename a tracked file or folder, staged as a rename.
    MovePath {
        from: std::path::PathBuf,
    },
    /// Reset the current branch to a revision, discarding changes.
    ResetHard {
        target: String,
    },
    AddRemote,
    EditRemoteUrl {
        name: String,
        url: String,
        /// Where pushes go instead, when the remote has a push URL.
        push_url: Option<String>,
        /// Push URLs past that one, which a new push URL replaces.
        more_push_urls: usize,
    },
    RenameRemote {
        name: String,
    },
    RemoveRemote {
        name: String,
    },
    DeleteRemoteBranch {
        remote: String,
        branch: String,
    },
    DeleteRemoteTag {
        remote: String,
        name: String,
    },
    /// Pushes a tag over the remote's tag of that name, as after moving it.
    ReplaceRemoteTag {
        remote: String,
        name: String,
    },
    /// A switch was refused; offer to stash first.
    CheckoutBlocked {
        target: Checkout,
        blocker: CheckoutBlocker,
    },
    /// Stash the uncommitted changes with an optional message.
    StashChanges,
    DropStash {
        index: usize,
        oid: Oid,
        message: String,
    },
    /// Push a stash to a remote, for another computer to get.
    SendStash {
        remote: String,
        oid: Oid,
        message: String,
    },
    /// Delete the stashes you sent to a remote.
    RemoveSentStashes {
        remote: String,
    },
    /// A new message for a stash.
    RenameStash {
        index: usize,
        oid: Oid,
        message: String,
    },
    /// A new branch where a stash was made, with the stash applied.
    StashBranch {
        index: usize,
        oid: Oid,
        message: String,
    },
    /// Check a branch out in a new folder; `branch` prefills the name.
    AddWorktree {
        branch: Option<String>,
    },
    /// `dirty` once Git refused because the worktree has changes.
    RemoveWorktree {
        path: PathBuf,
        dirty: bool,
    },
    /// Which of a remote's branches Fetch brings in.
    FetchBranches {
        remote: String,
    },
    /// Clone a repository into a folder of this one.
    AddSubmodule,
    RemoveSubmodule {
        path: PathBuf,
    },
    /// Where a submodule is cloned from and the branch it follows, as
    /// `.gitmodules` has them.
    EditSubmodule {
        path: PathBuf,
        url: String,
        branch: Option<String>,
    },
    /// Push the tags only here to `remote` and fetch the ones only there.
    SyncTags {
        remote: String,
    },
    /// A branch was dropped onto the current branch, or the current branch
    /// onto another: bring `revision` into the current branch.
    Integrate {
        revision: String,
    },
    /// Add a subtree, or pull or push one.
    Subtrees,
    /// Who made an annotated tag, its message, and whether its signature
    /// holds up.
    CheckTag {
        name: String,
    },
    /// Make `earlier` the parent of `root`, a first commit, and write it
    /// into the history built on it.
    JoinHistories {
        root: String,
        earlier: String,
    },
    /// Push every branch and tag to `target`, such as a new host, plus the
    /// branches only `from` has.
    CopyToRemote {
        target: String,
        from: Option<String>,
    },
    /// Merge several branches into the current one in one merge commit.
    MergeSeveral {
        /// The branches to choose from, local ones first.
        candidates: Vec<String>,
    },
}

impl RefDialog {
    /// Whether the dialog shows the name field.
    fn has_name(&self) -> bool {
        matches!(
            self,
            Self::CreateBranch { .. }
                | Self::PullFromHere { .. }
                | Self::StashBranch { .. }
                | Self::RenameBranch { .. }
                | Self::CreateTag { .. }
                | Self::AddRemote
                | Self::RenameRemote { .. }
                | Self::AddWorktree { .. }
                | Self::MovePath { .. }
        )
    }
}

/// How a dropped branch comes into the current one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntegrateMode {
    #[default]
    Merge,
    SquashMerge,
    Rebase,
}

const INTEGRATE_MODES: [(IntegrateMode, &str); 3] = [
    (IntegrateMode::Merge, "Merge"),
    (IntegrateMode::SquashMerge, "Squash"),
    (IntegrateMode::Rebase, "Rebase"),
];

/// A branch being dragged in the sidebar, by the revision it names, such as
/// `main` or `origin/main`. It draws itself under the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedBranch {
    pub revision: String,
}

impl Render for DraggedBranch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &UiTheme::read(cx).colors;
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(c.border)
            .bg(c.popover)
            .text_sm()
            .text_color(c.popover_foreground)
            .shadow_md()
            .child(
                lucide(LucideIcon::GitBranch)
                    .size(px(14.))
                    .text_color(c.popover_foreground),
            )
            .child(self.revision.clone())
    }
}

/// A branch name made from a title, such as `fix-the-sync-bar` for "Fix
/// the sync bar": its first six words in lowercase, joined by hyphens,
/// within `max` characters.
#[must_use]
pub fn branch_name_from_title(title: &str, max: usize) -> String {
    let mut name = String::new();
    for word in title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(6)
    {
        if !name.is_empty() && name.len() + 1 + word.len() > max {
            break;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.push_str(&word.to_ascii_lowercase());
    }
    name
}

/// What the panel asks its owner to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefsEvent {
    /// Show this diff, with this title, in the diff pane.
    ShowDiff(DiffTarget, SharedString),
    /// Select this commit in the History view.
    ShowInHistory(Oid),
    /// Open this folder (a worktree) in a tab.
    OpenRepository(PathBuf),
    /// Compare `head` against `base`.
    Compare { base: String, head: String },
    /// Publish a release for this tag on the hosted remote.
    CreateRelease(String),
    /// Show this pull request in Pull Requests.
    ShowPullRequest(u64),
    /// Review what changed on this remote branch (such as
    /// `origin/feature`) since you last looked.
    ReviewSinceLastLook(String),
    /// Show where this ref (a full ref name) has been, in the Reflog.
    ShowReflog(String),
    /// Push this new branch and open New Pull Request for it, titled
    /// `title`.
    CreatePullRequest { branch: String, title: String },
    /// Find out why this remote can't be reached.
    CheckConnection(String),
    /// Copy the `git request-pull` summary for this pushed branch.
    RequestPull(String),
}

/// Something to switch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checkout {
    Branch(String),
    /// Create a local branch tracking a remote branch.
    Remote {
        remote: String,
        branch: String,
        local: String,
    },
    Detached(String),
}

impl Checkout {
    fn label(&self) -> String {
        match self {
            Self::Branch(name) | Self::Remote { local: name, .. } => name.clone(),
            Self::Detached(revision) => revision.clone(),
        }
    }

    fn run(&self, repository: &bonsai_git::Repository) -> bonsai_git::Result<()> {
        match self {
            Self::Branch(name) => repository.checkout_branch(name),
            Self::Remote {
                remote,
                branch,
                local,
            } => repository.checkout_remote_branch(remote, branch, local),
            Self::Detached(revision) => repository.checkout_detached(revision),
        }
    }
}

/// Text inputs, created on first render because they need a window.
struct Inputs {
    name: Entity<InputState>,
    url: Entity<InputState>,
    /// Edit URL: where pushes go, when not to the URL.
    push_url: Entity<InputState>,
    message: Entity<TextareaState>,
    stash_message: Entity<InputState>,
    folder: Entity<InputState>,
    /// Subtrees: the other repository, its branch and the folder here.
    subtree_repository: Entity<InputState>,
    subtree_branch: Entity<InputState>,
    subtree_folder: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

/// A dialog field with a small caption above it.
fn labelled_field(
    label: &'static str,
    field: impl IntoElement,
    color: gpui_kit::Rgba,
) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(div().text_xs().text_color(color).child(label))
        .child(field)
}

/// Check Tag's findings: the signature's verdict, who signed and who
/// tagged, when, and the message.
fn render_tag_check(check: &bonsai_git::TagCheck, theme: &UiTheme) -> gpui_kit::Div {
    use bonsai_git::SignatureStatus as S;
    let c = &theme.colors;
    let (label, color, icon) = match check.signature.status {
        S::Unsigned => ("Not signed", c.muted_foreground, LucideIcon::Shield),
        S::Good => ("Verified", c.success, LucideIcon::ShieldCheck),
        S::GoodUntrusted => (
            "Untrusted key",
            c.warning,
            LucideIcon::ShieldExclamationPoint,
        ),
        S::Bad => ("Bad signature", c.destructive, LucideIcon::ShieldX),
        S::Unknown => ("Can't check", c.muted_foreground, LucideIcon::Shield),
    };
    let when = check
        .date
        .and_then(|time| u64::try_from(time).ok())
        .map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s))
        .map(crate::activity_panel::ago);
    let row = |key: &'static str, value: String| {
        div()
            .flex()
            .gap(px(8.))
            .text_sm()
            .child(
                div()
                    .w(px(72.))
                    .flex_none()
                    .text_color(c.muted_foreground)
                    .child(key),
            )
            .child(div().min_w_0().child(value))
    };
    let raw =
        matches!(check.signature.status, S::Bad | S::Unknown) && !check.signature.output.is_empty();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_sm()
                .text_color(color)
                .child(lucide(icon).size(px(16.)).text_color(color))
                .child(label),
        )
        .children(check.notes.iter().map(|note| {
            div()
                .flex()
                .gap(px(6.))
                .text_sm()
                .text_color(c.warning)
                .child(
                    lucide(LucideIcon::TriangleExclamationPoint)
                        .size(px(14.))
                        .text_color(c.warning),
                )
                .child(div().min_w_0().child(note.clone()))
        }))
        .when_some(check.signature.signer.clone(), |this, signer| {
            this.child(row("Key of", signer))
        })
        .when_some(check.tagger.clone(), |this, tagger| {
            this.child(row(
                "Tagged by",
                match &when {
                    Some(when) => format!("{tagger}, {when}"),
                    None => tagger,
                },
            ))
        })
        .when(!check.message.is_empty(), |this| {
            this.child(
                div()
                    .id("refs.check-tag.message")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .p(px(8.))
                    .text_sm()
                    .whitespace_normal()
                    .child(check.message.clone()),
            )
        })
        .when(raw, |this| {
            this.child(
                div()
                    .id("refs.check-tag.output")
                    .max_h(px(96.))
                    .overflow_y_scroll()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .font_family(theme.fonts.mono.clone())
                    .whitespace_normal()
                    .child(check.signature.output.clone()),
            )
        })
}

/// What New Branch starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewHistory {
    /// The start's commits, as usual.
    Continue,
    /// Nothing: no commits and no files.
    Empty,
    /// The start's files, staged, but none of its commits.
    KeepFiles,
}

/// What the Subtrees dialog does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubtreeChoice {
    action: bonsai_git::SubtreeAction,
    /// Fold the other repository's history into one commit.
    squash: bool,
}

impl Default for SubtreeChoice {
    fn default() -> Self {
        Self {
            action: bonsai_git::SubtreeAction::Add,
            squash: true,
        }
    }
}

/// The Integrate dialog's chosen merge options in a few words, for the
/// folded Options line; empty when none is set.
fn merge_options_summary(options: bonsai_git::MergeOptions, merging: bool) -> String {
    let mut parts = Vec::new();
    match options.prefer {
        Some(bonsai_git::Side::Ours) => parts.push("keep mine"),
        Some(bonsai_git::Side::Theirs) => parts.push("take theirs"),
        None => {}
    }
    if options.ignore_space {
        parts.push("ignore whitespace");
    }
    if options.no_commit && merging {
        parts.push("stop before committing");
    }
    let mut summary = parts.join(", ");
    if let Some(first) = summary.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    summary
}

/// A merge to try again: the revisions and how to merge them.
type RefusedMerge = (Vec<String>, MergeMode, bonsai_git::MergeOptions);

/// A merge preview being worked out, or worked out, for one revision.
struct MergePreviewState {
    revision: String,
    generation: u64,
    /// Whether the work tree had changes when asked, so a clean merge of
    /// the commits might still be refused.
    dirty: bool,
    result: Option<Result<bonsai_git::MergePreview, String>>,
    /// Rebasing onto it instead, commit by commit, once worked out.
    rebase: Option<Result<bonsai_git::RebasePreview, String>>,
    /// Stops the commit-by-commit check once no one is waiting for it.
    cancel: bonsai_git::CancelToken,
    /// Whether Rebase from the menu keeps the branch's merges, which the
    /// commit-by-commit check can't replay.
    keeps_merges: bool,
    /// Whether the Integrate dialog's rebase replays commits the revision
    /// has copies of, once someone chose; unchosen, it does when the
    /// revision changed or undid one of them since.
    reapply_copies: Option<bool>,
}

impl Drop for MergePreviewState {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What merging a revision into the current branch would meet.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MergeOutlook {
    Checking,
    /// No conflicts between the commits; `dirty` when the work tree has
    /// changes that could still get in the way.
    Clean {
        dirty: bool,
    },
    Conflicts(Vec<String>),
    /// Everything in it is already in the current branch.
    AlreadyMerged,
    /// The current branch only needs to move forward to it.
    FastForward,
}

impl MergeOutlook {
    fn from_preview(preview: &bonsai_git::MergePreview, dirty: bool) -> Self {
        if preview.ahead == 0 {
            Self::AlreadyMerged
        } else if !preview.conflicts.is_empty() {
            Self::Conflicts(preview.conflicts.clone())
        } else if preview.behind == 0 {
            Self::FastForward
        } else {
            Self::Clean { dirty }
        }
    }

    /// The short badge beside Merge or Squash Merge, and whether it warns.
    fn badge(&self, squash: bool) -> (String, bool) {
        match self {
            Self::Checking => ("Checking…".to_owned(), false),
            Self::Clean { .. } => ("No conflicts".to_owned(), false),
            Self::FastForward if squash => ("No conflicts".to_owned(), false),
            Self::FastForward => ("Fast-forward".to_owned(), false),
            Self::AlreadyMerged if squash => ("Nothing to merge".to_owned(), false),
            Self::AlreadyMerged => ("Already merged".to_owned(), false),
            Self::Conflicts(files) if files.len() == 1 => ("1 conflict".to_owned(), true),
            Self::Conflicts(files) => (format!("{} conflicts", files.len()), true),
        }
    }

    /// The badge beside Rebase: only a warning, since a rebase replays
    /// commits one at a time and can stop where a merge wouldn't.
    fn rebase_badge(&self) -> Option<(String, bool)> {
        matches!(self, Self::Conflicts(_)).then(|| ("May conflict".to_owned(), true))
    }

    /// The Integrate dialog's line, and whether it warns.
    fn note(&self, mode: IntegrateMode) -> Option<(String, bool)> {
        let rebase = mode == IntegrateMode::Rebase;
        Some(match self {
            Self::Conflicts(files) if rebase => (
                format!("May stop for conflicts in {}", file_list(files)),
                true,
            ),
            Self::Conflicts(files) => (format!("Conflicts in {}", file_list(files)), true),
            _ if rebase => return None,
            Self::Checking => ("Checking for conflicts…".to_owned(), false),
            Self::Clean { dirty: false } => ("Merges without conflicts".to_owned(), false),
            Self::Clean { dirty: true } => (
                "No conflicts between the commits, though your uncommitted changes could get in the way"
                    .to_owned(),
                false,
            ),
            Self::FastForward if mode == IntegrateMode::SquashMerge => {
                ("Merges without conflicts".to_owned(), false)
            }
            Self::FastForward => ("Fast-forwards: no merge commit needed".to_owned(), false),
            Self::AlreadyMerged => ("Already merged: there's nothing new to bring in".to_owned(), false),
        })
    }
}

/// A menu item's trailing badge, read from the panel as the menu draws,
/// so it fills in when the preview lands without rebuilding the menu.
fn outlook_badge(
    item: MenuItem,
    panel: WeakEntity<RefsPanel>,
    revision: String,
    badge: fn(&MergeOutlook) -> Option<(String, bool)>,
) -> MenuItem {
    item.trailing(move |_, cx| {
        let shown = panel
            .upgrade()
            .and_then(|panel| panel.read(cx).merge_outlook(&revision))
            .and_then(|outlook| badge(&outlook));
        let c = UiTheme::read(cx).colors;
        match shown {
            Some((text, warns)) => div()
                .text_xs()
                .text_color(if warns { c.warning } else { c.muted_foreground })
                .child(text)
                .into_any_element(),
            None => div().into_any_element(),
        }
    })
}

/// Rebase's badge: where replaying the branch's commits would first stop,
/// or, when Git can't replay them one by one, whether merging would
/// conflict.
fn rebase_badge(item: MenuItem, panel: WeakEntity<RefsPanel>, revision: String) -> MenuItem {
    item.trailing(move |_, cx| {
        let shown = panel.upgrade().and_then(|panel| {
            let panel = panel.read(cx);
            let keeps_merges = panel
                .merge_preview
                .as_ref()
                .is_some_and(|p| p.revision == revision && p.keeps_merges);
            let outlook = if keeps_merges {
                None
            } else {
                panel.rebase_outlook(&revision)
            };
            match outlook {
                Some(RebaseOutlook::Checking) => Some(("Checking…".to_owned(), false)),
                // Rebase from the menu asks first when the revision undid
                // or changed copies of the branch's commits.
                Some(RebaseOutlook::Ready(preview))
                    if preview.changed_copies().next().is_some() =>
                {
                    Some(("Asks about dropped commits".to_owned(), true))
                }
                Some(RebaseOutlook::Ready(preview)) => {
                    let replay =
                        preview.replay(panel.reapply_copies_for(&revision).unwrap_or(false));
                    match &replay.stop {
                        Some(stop) => Some((
                            format!("Stops at {} of {}", stop.position, replay.commits),
                            true,
                        )),
                        None if preview.up_to_date() => Some(("Up to date".to_owned(), false)),
                        None if preview.fast_forwards() => Some(("Fast-forward".to_owned(), false)),
                        None if replay.kept() == 0 => Some(("Nothing to replay".to_owned(), false)),
                        None if replay.complete => Some(("No conflicts".to_owned(), false)),
                        None => panel
                            .merge_outlook(&revision)
                            .and_then(|outlook| outlook.rebase_badge()),
                    }
                }
                None => panel
                    .merge_outlook(&revision)
                    .and_then(|outlook| outlook.rebase_badge()),
            }
        });
        let c = UiTheme::read(cx).colors;
        match shown {
            Some((text, warns)) => div()
                .text_xs()
                .text_color(if warns { c.warning } else { c.muted_foreground })
                .child(text)
                .into_any_element(),
            None => div().into_any_element(),
        }
    })
}

/// What replaying the current branch onto a revision would meet.
enum RebaseOutlook<'a> {
    Checking,
    Ready(&'a bonsai_git::RebasePreview),
}

/// The Integrate dialog's line for a rebase onto `target`, and whether
/// it warns. `reapply` when the rebase replays the commits `target` has
/// copies of.
fn rebase_note(
    preview: &bonsai_git::RebasePreview,
    target: &str,
    reapply: bool,
) -> Option<(String, bool)> {
    let commits = |n: usize| {
        if n == 1 {
            "1 commit".to_owned()
        } else {
            format!("{n} commits")
        }
    };
    let replay = preview.replay(reapply);
    let replays_copies = reapply && preview.with_copies.is_some();
    // Left out unseen, the copies the target changed or undid since lose
    // something here; replayed, only those it has all of are left out.
    let (left_out, lost) = if replays_copies {
        (replay.emptied.len(), 0)
    } else {
        let lost = preview.changed_copies().count();
        (preview.copies.len() - lost + replay.emptied.len(), lost)
    };
    Some(match &replay.stop {
        Some(stop) => (
            format!(
                "Stops at commit {} of {}, \u{201c}{}\u{201d}, for conflicts in {}",
                stop.position,
                replay.commits,
                stop.summary,
                file_list(&stop.files)
            ),
            true,
        ),
        None if preview.up_to_date() => ("Up to date: nothing to rebase".to_owned(), false),
        None if preview.fast_forwards() => (
            "Fast-forward: the branch has no commits of its own".to_owned(),
            false,
        ),
        None if !replay.complete => return None,
        None if replay.kept() == 0 && lost == 0 => (
            "Nothing to replay: the target already has the branch's changes".to_owned(),
            false,
        ),
        None => {
            let replays = match replay.kept() {
                0 => "Replays nothing".to_owned(),
                kept => format!("Replays {} without conflicts", commits(kept)),
            };
            let has = if !replays_copies && preview.unchecked_copies() > 0 {
                format!("leaves out {left_out} that {target} has copies of")
            } else {
                format!("leaves out {left_out} that {target} already has")
            };
            let undid = format!("drops {lost} that {target} undid or changed");
            match (left_out, lost) {
                (0, 0) => (replays, false),
                (_, 0) => (format!("{replays} and {has}"), false),
                (0, _) => (format!("{replays} and {undid}"), true),
                _ => (format!("{replays}, {has} and {undid}"), true),
            }
        }
    })
}

/// Whether a rebase replays the copies of its commits the target has,
/// unless someone chose: when some still change something or weren't
/// checked, unless replaying them stops at one for conflicts that a plain
/// rebase avoids; and whenever replaying them all goes through.
fn reapply_by_default(preview: &bonsai_git::RebasePreview) -> bool {
    let Some(replay) = &preview.with_copies else {
        return false;
    };
    let worth = preview.copies.iter().any(|c| {
        matches!(
            c.check,
            bonsai_git::CopyCheck::Changes | bonsai_git::CopyCheck::Unchecked
        )
    });
    (worth && stopping_copy(preview).is_none()) || replay.stop.is_none()
}

/// The copy a rebase replaying copies would stop at for conflicts, if any.
fn stopping_copy(preview: &bonsai_git::RebasePreview) -> Option<&bonsai_git::RebaseStop> {
    preview
        .with_copies
        .as_ref()?
        .stop
        .as_ref()
        .filter(|stop| preview.copies.iter().any(|c| c.oid == stop.oid))
}

/// Up to two file names, then how many more; folders only where two
/// files share a name.
pub(crate) fn file_list(files: &[String]) -> String {
    let base = |path: &String| {
        Path::new(path)
            .file_name()
            .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned())
    };
    let shared = files
        .iter()
        .any(|a| files.iter().filter(|b| base(a) == base(b)).count() > 1);
    let name = |path: &String| if shared { path.clone() } else { base(path) };
    match files {
        [] => String::new(),
        [one] => name(one),
        [one, two] => format!("{} and {}", name(one), name(two)),
        [one, two, rest @ ..] => {
            format!("{}, {} and {} more", name(one), name(two), rest.len())
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
pub struct RefsPanel {
    model: Entity<RepositoryModel>,
    menu: Entity<MenuState>,
    handle: DialogHandle,
    dialog: Option<RefDialog>,
    /// Set when a dialog should open on the next render.
    open_requested: bool,
    /// The window draws the dialogs, through [`RefsDialogs`].
    dialogs_apart: bool,
    /// A follow-up dialog an operation asks for (unmerged delete, blocked
    /// switch), picked up when the operation finishes.
    follow_up: Arc<Mutex<Option<RefDialog>>>,
    /// A worktree to open once the operation creating it succeeds.
    open_after: Arc<Mutex<Option<PathBuf>>>,
    /// The operation creating a branch for a pull request, by name, then
    /// the branch and the pull request's title.
    pull_after: Option<(SharedString, String, String)>,
    inputs: Option<Inputs>,
    checkout_new: bool,
    /// What a new branch starts with.
    new_history: NewHistory,
    /// How the Integrate dialog brings a dropped branch in.
    integrate_mode: IntegrateMode,
    /// What merging a revision into the current branch would meet, for
    /// the menu and the Integrate dialog.
    merge_preview: Option<MergePreviewState>,
    /// Counts merge previews asked for, so a late answer can't land in a
    /// newer one.
    merge_preview_generation: u64,
    /// What Subtrees does, and how.
    subtree: SubtreeChoice,
    /// The subtrees here, once read.
    subtrees: Option<Result<Vec<bonsai_git::Subtree>, String>>,
    /// Check Tag's findings, once read.
    tag_check: Option<Result<bonsai_git::TagCheck, String>>,
    /// Copy Everything's choices and what it would push, once listed.
    copy_remote_only: bool,
    copy_tags: bool,
    copy_plan: Option<Result<bonsai_git::CopyPlan, String>>,
    /// Branches to Fetch: what is set up now, and the choice being made.
    fetch_scope: Option<Result<bonsai_git::FetchScope, String>>,
    fetch_all: bool,
    fetch_chosen: Vec<String>,
    fetch_remove_others: bool,
    fetch_scope_load: u64,
    copy_plan_load: u64,
    /// What Join Histories would change, once worked out.
    join_plan: Option<Result<bonsai_git::JoinPlan, String>>,
    /// Where the remote's tag points, for an open Replace on Remote.
    remote_tag: Option<Result<bonsai_git::RemoteTag, String>>,
    /// The branches ticked in Merge Branches, in the order ticked.
    merge_chosen: Vec<String>,
    /// A merge Git refused because the histories share no commit, for
    /// Merge Anyway. Set by the merge itself, so it is only ever the one
    /// whose refusal the notice shows.
    unrelated: Arc<Mutex<Option<RefusedMerge>>>,
    /// For a rebase in the Integrate dialog: the branch's merges, for the
    /// revision they were counted against, and whether to keep them.
    branch_merges: Option<(String, bonsai_git::BranchMerges)>,
    /// For the same revision: whether it was rewritten since the current
    /// branch started from it, read with the merges.
    upstream_rewrite: Option<bonsai_git::UpstreamRewrite>,
    /// Whether a rebase onto a rewritten revision leaves out the old
    /// copies of its commits.
    leave_out_rewritten: bool,
    /// A menu Rebase is checking whether its base was rewritten.
    checking_rewrite: bool,
    /// For Sync Tags: how the tags differ from the remote's, once asked.
    tag_sync: Option<(String, Result<bonsai_git::TagSync, String>)>,
    /// Bumped on each Sync Tags load, so a slow answer for a dialog that
    /// was closed and opened again can't replace the fresh one.
    tag_sync_load: u64,
    keep_merges: bool,
    /// How the Integrate dialog's merge settles clashing lines, and
    /// whether it commits. Reset each time a dialog opens: taking one
    /// side's lines is a choice for one merge, not a preference.
    merge_options: bonsai_git::MergeOptions,
    /// Whether the Integrate dialog shows its merge options.
    merge_options_open: bool,
    /// The revision merges are being counted against, so a second count
    /// doesn't start or overwrite the user's choice.
    counting_merges: Option<String>,
    /// How Stash Changes stashes.
    stash_options: bonsai_git::StashOptions,
    /// The files Stash Changes stashes; all changes when empty.
    stash_paths: Vec<PathBuf>,
    collapsed_remotes: BTreeSet<String>,
    /// Sidebar sections folded down to their heading.
    collapsed_sections: BTreeSet<&'static str>,
    /// Open pull requests by branch, for badges.
    pulls: Option<(Entity<crate::branch_pull::BranchPull>, Subscription)>,
    /// What rows look up in the snapshot, kept in step with it.
    lookups: RowLookups,
    _events: Subscription,
}

/// What the sidebar's rows look up in the snapshot, worked out once when it
/// changes rather than on every frame: finding a branch's worktree resolves
/// paths on disk, the snapshot lists hidden refs in a `Vec`, and with 200
/// branches each remote branch's row would search them all.
#[derive(Debug, Default, PartialEq, Eq)]
struct RowLookups {
    /// Each branch checked out in a worktree other than this one, with
    /// that worktree's path as listed.
    elsewhere: HashMap<String, PathBuf>,
    /// The listed paths of the worktree that is this one.
    current: HashSet<PathBuf>,
    /// Hidden refs by short name: local branches and tags.
    hidden_heads: HashSet<String>,
    hidden_tags: HashSet<String>,
    /// The local branches' names, so checking out a remote branch knows
    /// whether a local branch of that name exists.
    local_branches: HashSet<String>,
    /// The remotes, then any remote only a remote branch names, each with
    /// its branches but `HEAD` in the snapshot's order.
    remotes: Vec<RemoteRows>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct RemoteRows {
    name: String,
    /// Each branch's name and whether it is hidden.
    branches: Vec<(String, bool)>,
}

impl RowLookups {
    fn new(snapshot: Option<&Snapshot>, root: &Path) -> Self {
        let mut lookups = Self::default();
        let Some(snapshot) = snapshot else {
            return lookups;
        };
        let root = canonical(root);
        for worktree in &snapshot.worktrees {
            if canonical(&worktree.path) == root {
                lookups.current.insert(worktree.path.clone());
            } else if let Some(branch) = &worktree.branch {
                // The first listed wins, as a search through the list would.
                lookups
                    .elsewhere
                    .entry(branch.clone())
                    .or_insert_with(|| worktree.path.clone());
            }
        }
        let mut hidden_remotes = HashSet::new();
        for full in &snapshot.hidden {
            if let Some(name) = full.strip_prefix("refs/heads/") {
                lookups.hidden_heads.insert(name.to_owned());
            } else if let Some(name) = full.strip_prefix("refs/remotes/") {
                hidden_remotes.insert(name);
            } else if let Some(name) = full.strip_prefix("refs/tags/") {
                lookups.hidden_tags.insert(name.to_owned());
            }
        }
        lookups.local_branches = snapshot.branches.iter().map(|b| b.name.clone()).collect();
        let mut index: HashMap<&str, usize> = HashMap::new();
        let remotes = snapshot.remotes.iter().map(|r| r.name.as_str());
        for name in remotes.chain(snapshot.remote_branches.iter().map(|b| b.remote.as_str())) {
            index.entry(name).or_insert_with(|| {
                lookups.remotes.push(RemoteRows {
                    name: name.to_owned(),
                    branches: Vec::new(),
                });
                lookups.remotes.len() - 1
            });
        }
        for branch in &snapshot.remote_branches {
            if branch.name == "HEAD" {
                continue;
            }
            let hidden = !hidden_remotes.is_empty()
                && hidden_remotes.contains(format!("{}/{}", branch.remote, branch.name).as_str());
            lookups.remotes[index[branch.remote.as_str()]]
                .branches
                .push((branch.name.clone(), hidden));
        }
        lookups
    }
}

impl EventEmitter<RefsEvent> for RefsPanel {}

impl RefsPanel {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            if let RepositoryEvent::SnapshotChanged = event {
                this.update_lookups(cx);
            }
            if let RepositoryEvent::OperationFinished { name, error, .. } = event {
                if this
                    .pull_after
                    .as_ref()
                    .is_some_and(|(operation, ..)| operation == name)
                    && let Some((_, branch, title)) = this.pull_after.take()
                    && error.is_none()
                {
                    cx.emit(RefsEvent::CreatePullRequest { branch, title });
                }
                let next = this.follow_up.lock().ok().and_then(|mut slot| slot.take());
                if let Some(next) = next {
                    this.show(next, cx);
                }
                let open = this.open_after.lock().ok().and_then(|mut slot| slot.take());
                if let Some(path) = open.filter(|_| error.is_none()) {
                    cx.emit(RefsEvent::OpenRepository(path));
                }
            }
            cx.notify();
        });
        let lookups = {
            let model = model.read(cx);
            RowLookups::new(model.snapshot(), model.repository().root())
        };
        Self {
            model,
            menu: cx.new(|cx| MenuState::new(Vec::new(), cx)),
            handle: DialogHandle::new(false),
            dialog: None,
            open_requested: false,
            dialogs_apart: false,
            follow_up: Arc::new(Mutex::new(None)),
            open_after: Arc::new(Mutex::new(None)),
            pull_after: None,
            inputs: None,
            checkout_new: true,
            new_history: NewHistory::Continue,
            integrate_mode: IntegrateMode::Merge,
            merge_preview: None,
            merge_preview_generation: 0,
            merge_chosen: Vec::new(),
            subtree: SubtreeChoice::default(),
            subtrees: None,
            tag_check: None,
            join_plan: None,
            copy_remote_only: true,
            copy_tags: true,
            copy_plan: None,
            fetch_scope: None,
            fetch_all: true,
            fetch_chosen: Vec::new(),
            fetch_remove_others: false,
            fetch_scope_load: 0,
            copy_plan_load: 0,
            remote_tag: None,
            unrelated: Arc::default(),
            branch_merges: None,
            upstream_rewrite: None,
            leave_out_rewritten: true,
            checking_rewrite: false,
            tag_sync: None,
            tag_sync_load: 0,
            keep_merges: false,
            merge_options: bonsai_git::MergeOptions::default(),
            merge_options_open: false,
            counting_merges: None,
            stash_options: bonsai_git::StashOptions {
                include_untracked: true,
                ..bonsai_git::StashOptions::default()
            },
            stash_paths: Vec::new(),
            collapsed_remotes: BTreeSet::new(),
            collapsed_sections: BTreeSet::new(),
            pulls: None,
            lookups,
            _events: events,
        }
    }

    fn update_lookups(&mut self, cx: &gpui_kit::App) {
        let model = self.model.read(cx);
        self.lookups = RowLookups::new(model.snapshot(), model.repository().root());
    }

    /// Shows each branch's open pull request from `pulls`.
    pub fn set_pulls(
        &mut self,
        pulls: Entity<crate::branch_pull::BranchPull>,
        cx: &mut Context<Self>,
    ) {
        let observe = cx.observe(&pulls, |_, _, cx| cx.notify());
        self.pulls = Some((pulls, observe));
    }

    #[must_use]
    pub fn dialog(&self) -> Option<&RefDialog> {
        self.dialog.as_ref()
    }

    /// Opens a dialog on the next render.
    pub fn show(&mut self, dialog: RefDialog, cx: &mut Context<Self>) {
        self.stash_paths.clear();
        // A way to stash once, not a preference.
        self.stash_options.only_staged = false;
        self.merge_options = bonsai_git::MergeOptions::default();
        self.merge_options_open = false;
        self.copy_remote_only = true;
        self.copy_tags = true;
        self.fetch_remove_others = false;
        self.dialog = Some(dialog);
        self.open_requested = true;
        self.new_history = NewHistory::Continue;
        // The branch may have moved since they were last counted.
        self.branch_merges = None;
        self.counting_merges = None;
        self.load_branch_merges(cx);
        self.load_tag_sync(cx);
        self.load_subtrees(cx);
        self.load_tag_check(cx);
        self.load_join_plan(cx);
        self.load_copy_plan(cx);
        self.load_fetch_scope(cx);
        self.load_remote_tag(cx);
        cx.notify();
    }

    /// Asks the remote where its tag points for an open Replace on
    /// Remote, so the push only replaces what the dialog showed.
    fn load_remote_tag(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::ReplaceRemoteTag { remote, name }) = self.dialog.clone() else {
            return;
        };
        self.remote_tag = None;
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let (remote, name) = (remote.clone(), name.clone());
                    async move {
                        repository
                            .remote_tag(&remote, &name)
                            .map_err(|error| error.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if matches!(&this.dialog, Some(RefDialog::ReplaceRemoteTag { remote: r, name: n }) if *r == remote && *n == name)
                {
                    this.remote_tag = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads which branches an open Branches to Fetch dialog's remote
    /// fetches, and asks the remote which it has.
    fn load_fetch_scope(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::FetchBranches { remote }) = self.dialog.clone() else {
            return;
        };
        self.fetch_scope = None;
        self.fetch_scope_load += 1;
        let load = self.fetch_scope_load;
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let remote = remote.clone();
                    async move {
                        repository
                            .fetch_scope(&remote)
                            .map_err(|error| error.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.fetch_scope_load == load
                    && matches!(&this.dialog, Some(RefDialog::FetchBranches { remote: r }) if *r == remote)
                {
                    if let Ok(scope) = &found {
                        this.fetch_all = scope.all;
                        // Fetching a branch the remote deleted fails.
                        this.fetch_chosen = scope
                            .chosen
                            .iter()
                            .filter(|branch| !scope.gone.contains(branch))
                            .cloned()
                            .collect();
                    }
                    this.fetch_scope = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Ticks or unticks a branch in Branches to Fetch.
    pub fn choose_to_fetch(&mut self, branch: &str, chosen: bool, cx: &mut Context<Self>) {
        self.fetch_chosen.retain(|other| other != branch);
        if chosen {
            self.fetch_chosen.push(branch.to_owned());
        }
        cx.notify();
    }

    /// Whether Branches to Fetch would change anything.
    fn fetch_choice_changed(&self) -> bool {
        let Some(Ok(scope)) = &self.fetch_scope else {
            return false;
        };
        if self.fetch_all {
            return !scope.all;
        }
        let chosen: std::collections::HashSet<&String> = self.fetch_chosen.iter().collect();
        let now: std::collections::HashSet<&String> = scope.chosen.iter().collect();
        !chosen.is_empty() && (scope.all || chosen != now)
    }

    /// Lists what an open Copy Everything would push.
    fn load_copy_plan(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::CopyToRemote { target, from }) = self.dialog.clone() else {
            return;
        };
        self.copy_plan = None;
        self.copy_plan_load += 1;
        let load = self.copy_plan_load;
        let from = from.filter(|_| self.copy_remote_only);
        let tags = self.copy_tags;
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let (target, from) = (target.clone(), from.clone());
                    async move {
                        repository
                            .copy_plan(&target, from.as_deref(), tags)
                            .map_err(|error| error.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.copy_plan_load == load
                    && matches!(&this.dialog, Some(RefDialog::CopyToRemote { target: t, .. }) if *t == target)
                {
                    this.copy_plan = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_copy_choice(&mut self, remote_only: bool, tags: bool, cx: &mut Context<Self>) {
        self.copy_remote_only = remote_only;
        self.copy_tags = tags;
        self.load_copy_plan(cx);
        cx.notify();
    }

    /// Works out what an open Join Histories would change.
    fn load_join_plan(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::JoinHistories { root, earlier }) = self.dialog.clone() else {
            return;
        };
        self.join_plan = None;
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let (root, earlier) = (root.clone(), earlier.clone());
                    async move {
                        repository
                            .join_plan(&root, &earlier)
                            .map_err(|error| error.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if matches!(&this.dialog, Some(RefDialog::JoinHistories { root: r, earlier: e }) if *r == root && *e == earlier)
                {
                    this.join_plan = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads the tag and checks its signature for an open Check Tag.
    fn load_tag_check(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::CheckTag { name }) = self.dialog.clone() else {
            return;
        };
        self.tag_check = None;
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let name = name.clone();
                    async move {
                        repository
                            .check_tag(&name)
                            .map_err(|error| error.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Only for the tag still open: another may have been since.
                if matches!(&this.dialog, Some(RefDialog::CheckTag { name: open }) if *open == name)
                {
                    this.tag_check = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads the subtrees for an open Subtrees dialog.
    fn load_subtrees(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.dialog, Some(RefDialog::Subtrees)) {
            return;
        }
        self.subtrees = None;
        self.subtree.action = bonsai_git::SubtreeAction::Add;
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    if repository.has_subtree() {
                        repository.subtrees().map_err(|error| error.to_string())
                    } else {
                        Err("This Git has no git subtree. Install Git from git-scm.com or Homebrew, which include it.".to_owned())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.subtrees = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// Fills Subtrees in from a subtree found here, to pull or push it.
    pub fn pick_subtree(
        &mut self,
        subtree: &bonsai_git::Subtree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subtree.action == bonsai_git::SubtreeAction::Add {
            self.subtree.action = bonsai_git::SubtreeAction::Pull;
        }
        if let Some(inputs) = &self.inputs {
            for (input, value) in [
                (&inputs.subtree_folder, Some(subtree.prefix.clone())),
                (&inputs.subtree_repository, subtree.repository.clone()),
                (&inputs.subtree_branch, subtree.branch.clone()),
            ] {
                input.update(cx, |input, cx| {
                    input.set_value(value.unwrap_or_default(), window, cx);
                });
            }
        }
        cx.notify();
    }

    pub fn set_subtree_action(
        &mut self,
        action: bonsai_git::SubtreeAction,
        cx: &mut Context<Self>,
    ) {
        self.subtree.action = action;
        cx.notify();
    }

    /// The repository, branch and folder Subtrees would use: the folder
    /// named after the repository when Add leaves it empty.
    fn subtree_fields(&self, cx: &gpui_kit::App) -> (String, String, String) {
        let Some(inputs) = &self.inputs else {
            return Default::default();
        };
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let repository = read(&inputs.subtree_repository);
        let mut folder = read(&inputs.subtree_folder).trim_matches('/').to_owned();
        if folder.is_empty() && self.subtree.action == bonsai_git::SubtreeAction::Add {
            folder = bonsai_git::subtree_folder_for(&repository);
        }
        (repository, read(&inputs.subtree_branch), folder)
    }

    /// Why Subtrees can't run yet, if it can't; empty when a field is
    /// just not filled in yet.
    fn subtree_problem(&self, cx: &gpui_kit::App) -> Option<String> {
        if let Some(Err(error)) = &self.subtrees {
            return Some(error.clone());
        }
        let (repository, branch, folder) = self.subtree_fields(cx);
        if repository.is_empty() || branch.is_empty() {
            return Some(String::new());
        }
        if let Some(problem) = bonsai_git::subtree_prefix_problem(&folder) {
            return Some(problem.to_owned());
        }
        let root = self.model.read(cx).repository().root().join(&folder);
        match self.subtree.action {
            bonsai_git::SubtreeAction::Add if root.exists() => {
                Some(format!("{folder} already exists. Choose a new folder."))
            }
            bonsai_git::SubtreeAction::Pull | bonsai_git::SubtreeAction::Push if !root.is_dir() => {
                Some(format!("There is no folder {folder}."))
            }
            _ => None,
        }
    }

    /// Asks the remote of an open Sync Tags dialog which tags differ.
    fn load_tag_sync(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::SyncTags { remote }) = &self.dialog else {
            return;
        };
        self.tag_sync = None;
        self.tag_sync_load += 1;
        let load = self.tag_sync_load;
        let remote = remote.clone();
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let asked = remote.clone();
            let sync = cx
                .background_spawn(async move { repository.tag_sync(&asked) })
                .await
                .map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                if this.tag_sync_load == load
                    && matches!(&this.dialog, Some(RefDialog::SyncTags { remote: open }) if *open == remote)
                {
                    this.tag_sync = Some((remote, sync));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The loaded tag differences for the open Sync Tags dialog.
    fn loaded_tag_sync(&self, remote: &str) -> Option<&Result<bonsai_git::TagSync, String>> {
        self.tag_sync
            .as_ref()
            .filter(|(asked, _)| asked == remote)
            .map(|(_, sync)| sync)
    }

    /// Counts the current branch's merges when the Integrate dialog is set
    /// to rebase, to offer keeping them.
    fn load_branch_merges(&mut self, cx: &mut Context<Self>) {
        let Some(RefDialog::Integrate { revision }) = &self.dialog else {
            return;
        };
        if self.integrate_mode != IntegrateMode::Rebase
            || self
                .branch_merges
                .as_ref()
                .is_some_and(|(r, _)| r == revision)
            || self.counting_merges.as_ref() == Some(revision)
        {
            return;
        }
        self.branch_merges = None;
        let revision = revision.clone();
        self.counting_merges = Some(revision.clone());
        let repository = self.model.read(cx).repository().clone();
        cx.spawn(async move |this, cx| {
            let counted = revision.clone();
            let (merges, rewrite) = cx
                .background_spawn(async move {
                    (
                        repository.branch_merges(&counted),
                        repository.upstream_rewrite(&counted).ok().flatten(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.counting_merges.as_ref() != Some(&revision) {
                    return;
                }
                this.counting_merges = None;
                let Ok(merges) = merges else {
                    return;
                };
                this.keep_merges = merges.keep_by_default();
                this.branch_merges = Some((revision, merges));
                // Left out by default only when the base has new copies:
                // otherwise they may be this branch's own work.
                this.leave_out_rewritten = rewrite.as_ref().is_some_and(|r| r.rewritten);
                this.upstream_rewrite = rewrite;
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the Integrate dialog's rebase keeps merges, once they've
    /// been counted for `revision`.
    fn keep_merges_for(&self, revision: &str) -> Option<bool> {
        self.branch_merges
            .as_ref()
            .filter(|(counted, _)| counted == revision)
            .map(|_| self.keep_merges)
    }

    /// A branch was dropped onto another in the sidebar. When either is
    /// the current branch, asks how to bring the other into it; anything
    /// else is ignored.
    pub fn drop_branch(&mut self, dragged: &str, target: &str, cx: &mut Context<Self>) {
        if let Some(revision) = self.integrate_target(dragged, target, cx) {
            self.integrate_mode = IntegrateMode::Merge;
            self.load_merge_preview(revision.clone(), revision.clone(), cx);
            self.show(RefDialog::Integrate { revision }, cx);
        }
    }

    /// Rebases onto `revision`, unless it was rewritten since the current
    /// branch started from it: then the Integrate dialog opens set to
    /// rebase, to show the old commits it would leave out.
    pub fn rebase_unless_rewritten(&mut self, revision: String, cx: &mut Context<Self>) {
        if self.checking_rewrite {
            return;
        }
        self.checking_rewrite = true;
        let repository = self.model.read(cx).repository().clone();
        let onto = revision.clone();
        let task = cx.background_spawn(async move { repository.upstream_rewrite(&onto) });
        cx.spawn(async move |this, cx| {
            let rewritten = matches!(task.await, Ok(Some(_)));
            let _ = this.update(cx, |this, cx| {
                this.checking_rewrite = false;
                // Something else was asked for meanwhile.
                if this.dialog.is_some() || this.model.read(cx).running().is_some() {
                    return;
                }
                // Commits the revision undid or changed since are worth a
                // look before the rebase drops them.
                let changed_copies = matches!(
                    this.rebase_outlook(&revision),
                    Some(RebaseOutlook::Ready(preview)) if preview.changed_copies().next().is_some()
                );
                if rewritten || changed_copies {
                    this.review_rebase(revision, cx);
                } else {
                    let reapply = this.reapply_copies_for(&revision);
                    this.rebase(revision, None, reapply, cx);
                }
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub(crate) fn is_set_to_rebase(&self) -> bool {
        self.integrate_mode == IntegrateMode::Rebase
    }

    /// Opens the Integrate dialog for rebasing onto `revision`.
    pub fn review_rebase(&mut self, revision: String, cx: &mut Context<Self>) {
        self.review_merge(revision, cx);
        self.set_integrate_mode(IntegrateMode::Rebase, cx);
    }

    /// Opens the Integrate dialog for merging `revision`.
    pub fn review_merge(&mut self, revision: String, cx: &mut Context<Self>) {
        self.integrate_mode = IntegrateMode::Merge;
        self.load_merge_preview(revision.clone(), revision.clone(), cx);
        self.show(RefDialog::Integrate { revision }, cx);
    }

    /// Opens the Integrate dialog for merging `revision`, its options
    /// unfolded.
    pub fn merge_with_options(&mut self, revision: String, cx: &mut Context<Self>) {
        self.review_merge(revision, cx);
        self.merge_options_open = true;
    }

    /// The branch a drop of `dragged` onto `target` brings into the current
    /// branch, if the drop means anything.
    /// What to call the branch `name` (`origin/main` for a remote one) in a
    /// Git command: Git takes a tag of the same name first.
    pub(crate) fn branch_revision(&self, name: &str, cx: &gpui_kit::App) -> String {
        self.model.read(cx).snapshot().map_or_else(
            || name.to_owned(),
            |s| crate::workspace::branch_picker::branch_revision(s, name),
        )
    }

    fn integrate_target(&self, dragged: &str, target: &str, cx: &gpui_kit::App) -> Option<String> {
        let current = self.current_branch(cx)?;
        let other = if target == current {
            dragged
        } else if dragged == current {
            target
        } else {
            return None;
        };
        (other != current).then(|| self.branch_revision(other, cx))
    }

    pub fn set_integrate_mode(&mut self, mode: IntegrateMode, cx: &mut Context<Self>) {
        self.integrate_mode = mode;
        self.load_branch_merges(cx);
        cx.notify();
    }

    /// Whether Stash Changes offers stashing only the staged changes:
    /// for every file, with something staged, and a new enough Git.
    fn only_staged_offered(&self, cx: &gpui_kit::App) -> bool {
        let model = self.model.read(cx);
        self.stash_paths.is_empty()
            && model.repository().git().version() >= bonsai_git::StashOptions::ONLY_STAGED_SINCE
            && model
                .snapshot()
                .is_some_and(|snapshot| snapshot.changes.iter().any(bonsai_git::Change::is_staged))
    }

    /// Asks for a message, then stashes only `paths`.
    pub fn show_stash_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.show(RefDialog::StashChanges, cx);
        self.stash_paths = paths;
    }

    /// The files the open Stash Changes dialog stashes; empty for all.
    #[must_use]
    pub fn stash_paths(&self) -> &[PathBuf] {
        &self.stash_paths
    }

    fn snapshot<'a>(&self, cx: &'a gpui_kit::App) -> Option<&'a Snapshot> {
        self.model.read(cx).snapshot()
    }

    /// Switches, asking to stash first when local changes are in the way.
    pub fn checkout(&mut self, target: Checkout, cx: &mut Context<Self>) {
        let slot = self.follow_up.clone();
        let name = format!("Switch to {}", target.label());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| match target.run(repository) {
                    Err(error) => match error.checkout_blocker() {
                        Some(blocker) => {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(RefDialog::CheckoutBlocked { target, blocker });
                            }
                            Ok(())
                        }
                        None => Err(error),
                    },
                    ok => ok,
                },
                cx,
            );
        });
    }

    fn stash_and_checkout(&mut self, target: Checkout, cx: &mut Context<Self>) {
        let name = format!("Stash and switch to {}", target.label());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    repository.stash_all(&format!("Before switching to {}", target.label()))?;
                    target.run(repository)
                },
                cx,
            );
        });
    }

    /// Deletes a branch, asking before forcing one that is not merged.
    pub fn delete_branch(&mut self, name: String, force: bool, cx: &mut Context<Self>) {
        let slot = self.follow_up.clone();
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Delete branch {name}"),
                move |repository| match repository.delete_branch(&name, force) {
                    Err(error) if !force && error.is_not_fully_merged() => {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(RefDialog::DeleteBranch {
                                name,
                                unmerged: true,
                            });
                        }
                        Ok(())
                    }
                    result => result,
                },
                cx,
            );
        });
    }

    fn root(&self, cx: &gpui_kit::App) -> PathBuf {
        self.model.read(cx).repository().root().to_path_buf()
    }

    /// The worktree with `branch` checked out, other than this one.
    fn worktree_of<'a>(&self, branch: &str, snapshot: &'a Snapshot) -> Option<&'a Worktree> {
        let path = self.lookups.elsewhere.get(branch)?;
        snapshot
            .worktrees
            .iter()
            .find(|w| &w.path == path && w.branch.as_deref() == Some(branch))
    }

    /// Where a new worktree goes: the folder the person typed, or a sibling
    /// of the main worktree named after the branch.
    fn worktree_folder(&self, cx: &gpui_kit::App) -> PathBuf {
        let typed = self
            .inputs
            .as_ref()
            .map_or_default(|i| i.folder.read(cx).value().trim().to_owned());
        if !typed.is_empty() {
            return expand_home(&typed);
        }
        let main = self
            .snapshot(cx)
            .and_then(|s| s.worktrees.iter().find(|w| w.main))
            .map_or_else(|| self.root(cx), |w| w.path.clone());
        default_worktree_folder(&main, &self.name_value(cx))
    }

    /// Removes a worktree, asking before forcing one with changes.
    pub fn remove_worktree(&mut self, path: PathBuf, force: bool, cx: &mut Context<Self>) {
        let slot = self.follow_up.clone();
        let name = format!(
            "Remove worktree {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        self.run(
            name,
            move |repository| {
                let ask = || {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(RefDialog::RemoveWorktree {
                            path: path.clone(),
                            dirty: true,
                        });
                    }
                    Ok(())
                };
                if !force && repository.worktree_hides_work(&path) {
                    return ask();
                }
                match repository.remove_worktree(&path, force) {
                    // Git's own words. Bonsai's refusal can quote a commit
                    // that has them in its summary.
                    Err(error @ bonsai_git::Error::Failed { .. })
                        if !force && error.to_string().contains("--force") =>
                    {
                        ask()
                    }
                    result => result,
                }
            },
            cx,
        );
    }

    /// Asks for a new location for the worktree at `path` and moves it.
    fn move_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let parent = path.parent().unwrap_or(&path).to_path_buf();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let to = cx.prompt_for_new_path(&parent, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(to))) = to.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.run(
                    format!("Move {name}"),
                    move |repository| repository.move_worktree(&path, &to),
                    cx,
                );
            });
        })
        .detach();
    }

    /// Asks where a missing worktree's folder went, and reconnects it.
    fn find_moved_worktree(&mut self, entry: PathBuf, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Reconnect".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                view.run(
                    format!("Reconnect {name}"),
                    move |repository| repository.repair_worktree(&entry, &path),
                    cx,
                );
            });
        })
        .detach();
    }

    fn worktree_menu(
        &self,
        worktree: &Worktree,
        current: bool,
        cx: &mut Context<Self>,
    ) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let path = worktree.path.clone();
        let mut items = Vec::new();
        // Git doesn't call a locked worktree prunable, even when its
        // folder is gone, as on an unplugged drive.
        let missing = worktree_missing(worktree);
        if !current && !missing {
            items.push(
                MenuItem::new("refs.worktree.open", "Open in Tab")
                    .icon(LucideIcon::AppWindow)
                    .on_click(with(&this, {
                        let path = path.clone();
                        move |_, _, cx| cx.emit(RefsEvent::OpenRepository(path.clone()))
                    })),
            );
        }
        if !missing {
            let reveal = path.clone();
            items.push(
                MenuItem::new("refs.worktree.reveal", "Show in Finder")
                    .icon(LucideIcon::FolderOpen)
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            );
        }
        let copy = path.to_string_lossy().into_owned();
        items.push(
            MenuItem::new("refs.worktree.copy", "Copy Path")
                .icon(LucideIcon::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                }),
        );
        let locked = worktree.locked.is_some();
        if !worktree.main && (!missing || locked) {
            items.push(MenuItem::separator());
            if !current && !missing {
                items.push(
                    MenuItem::new("refs.worktree.move", "Move…")
                        .icon(LucideIcon::FolderInput)
                        .disabled(locked)
                        .on_click(with(&this, {
                            let path = path.clone();
                            move |view, _, cx| view.move_worktree(path.clone(), cx)
                        })),
                );
            }
            items.push(
                MenuItem::new("refs.worktree.lock", if locked { "Unlock" } else { "Lock" })
                    .icon(if locked {
                        LucideIcon::LockOpen
                    } else {
                        LucideIcon::Lock
                    })
                    .on_click(with(&this, {
                        let path = path.clone();
                        move |view, _, cx| {
                            let path = path.clone();
                            let name = path.file_name().unwrap_or_default().to_string_lossy();
                            if locked {
                                view.run(
                                    format!("Unlock {name}"),
                                    move |repository| repository.unlock_worktree(&path),
                                    cx,
                                );
                            } else {
                                view.run(
                                    format!("Lock {name}"),
                                    move |repository| repository.lock_worktree(&path),
                                    cx,
                                );
                            }
                        }
                    })),
            );
        }
        if missing {
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new("refs.worktree.find", "Find Moved Folder…")
                    .icon(LucideIcon::FolderSearch)
                    .on_click(with(&this, {
                        let path = path.clone();
                        move |view, _, cx| view.find_moved_worktree(path.clone(), cx)
                    })),
            );
        }
        if worktree.prunable {
            items.push(
                MenuItem::new("refs.worktree.prune", "Forget Missing Worktrees")
                    .icon(LucideIcon::Eraser)
                    .on_click(with(&this, |view, _, cx| {
                        view.run(
                            "Prune worktrees".to_owned(),
                            bonsai_git::Repository::prune_worktrees,
                            cx,
                        );
                    })),
            );
        } else if !worktree.main && !current {
            items.push(
                MenuItem::new("refs.worktree.remove", "Remove…")
                    .icon(LucideIcon::Trash)
                    .disabled(worktree.locked.is_some())
                    .on_click(show(
                        &this,
                        RefDialog::RemoveWorktree { path, dirty: false },
                    )),
            );
        }
        items
    }

    /// Applies a stash; `pop` drops it too when it applied without
    /// conflicts. Conflicts show up in Changes, and the stash stays.
    pub fn apply_stash(&mut self, stash: &Stash, pop: bool, cx: &mut Context<Self>) {
        self.apply_stash_with(stash, pop, false, cx);
    }

    /// [`Self::apply_stash`], staging again what was staged when the stash
    /// was made when `keep_staged`.
    pub fn apply_stash_with(
        &mut self,
        stash: &Stash,
        pop: bool,
        keep_staged: bool,
        cx: &mut Context<Self>,
    ) {
        let (index, oid) = (stash.index, stash.oid.clone());
        let name = format!(
            "{} stash {}",
            if pop { "Pop" } else { "Apply" },
            stash.message
        );
        self.run(
            name,
            move |repository| match repository.stash_apply_with(index, &oid, pop, keep_staged)? {
                Integration::Completed => Ok(()),
                Integration::Conflicts if pop => Err(bonsai_git::Error::Refused(
                    "The stash conflicts with your changes. Resolve the conflicts in Changes; the stash was kept."
                        .to_owned(),
                )),
                Integration::Conflicts if keep_staged => Err(bonsai_git::Error::Refused(
                    "The stash conflicts with your changes, so what was staged wasn't staged again. Resolve the conflicts in Changes."
                        .to_owned(),
                )),
                Integration::Conflicts => Err(bonsai_git::Error::Refused(
                    "The stash conflicts with your changes. Resolve the conflicts in Changes."
                        .to_owned(),
                )),
            },
            cx,
        );
    }

    /// Moves tag `name` to `target` here; Undo moves it back.
    pub fn move_tag(&mut self, name: String, target: String, cx: &mut Context<Self>) {
        let short: String = target.chars().take(7).collect();
        self.run(
            format!("Move tag {name} to {short}"),
            move |repository| repository.move_tag(&name, &target),
            cx,
        );
    }

    /// Shows a stash's tracked changes in the diff pane.
    pub fn view_stash(&mut self, stash: &Stash, cx: &mut Context<Self>) {
        cx.emit(RefsEvent::ShowDiff(
            stash_diff(&stash.oid),
            SharedString::from(stash_title(&stash.message).0),
        ));
    }

    fn stash_menu(&self, stash: &Stash, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let item = |id: &'static str, label: &'static str, icon: LucideIcon| {
            MenuItem::new(id, label).icon(icon)
        };
        let (apply, pop, view) = (stash.clone(), stash.clone(), stash.clone());
        let staged = stash.clone();
        let mut items = vec![
            item("refs.stash.apply", "Apply", LucideIcon::ArchiveArrowUp).on_click(with(
                &this,
                move |view, _, cx| {
                    view.apply_stash(&apply, false, cx);
                },
            )),
            item("refs.stash.pop", "Apply and Drop", LucideIcon::PackageOpen).on_click(with(
                &this,
                move |view, _, cx| {
                    view.apply_stash(&pop, true, cx);
                },
            )),
            item(
                "refs.stash.apply-staged",
                "Apply, Keeping What Was Staged",
                LucideIcon::ListChecks,
            )
            .description("Stages again what was staged when you stashed")
            .on_click(with(&this, move |view, _, cx| {
                view.apply_stash_with(&staged, false, true, cx);
            })),
            item("refs.stash.view", "View Changes", LucideIcon::FileDiff)
                .on_click(with(&this, move |panel, _, cx| panel.view_stash(&view, cx))),
            item(
                "refs.stash.branch",
                "New Branch from Stash…",
                LucideIcon::GitBranchPlus,
            )
            .on_click(show(
                &this,
                RefDialog::StashBranch {
                    index: stash.index,
                    oid: stash.oid.clone(),
                    message: stash.message.clone(),
                },
            )),
            item("refs.stash.rename", "Rename…", LucideIcon::PenLine).on_click(show(
                &this,
                RefDialog::RenameStash {
                    index: stash.index,
                    oid: stash.oid.clone(),
                    message: stash.message.clone(),
                },
            )),
        ];
        items.extend(self.send_stash_item(stash, cx));
        items.extend([
            MenuItem::separator(),
            item("refs.stash.drop", "Drop…", LucideIcon::Trash).on_click(show(
                &this,
                RefDialog::DropStash {
                    index: stash.index,
                    oid: stash.oid.clone(),
                    message: stash.message.clone(),
                },
            )),
        ]);
        items
    }

    /// "Send to origin", or a submenu of remotes when there are several:
    /// pushes the stash for another computer to get.
    fn send_stash_item(&self, stash: &Stash, cx: &mut Context<Self>) -> Option<MenuItem> {
        let this = cx.entity().downgrade();
        let remotes: Vec<String> = self
            .snapshot(cx)?
            .remotes
            .iter()
            .map(|remote| remote.name.clone())
            .collect();
        let send = |remote: &String, label: String| {
            let (remote, oid) = (remote.clone(), stash.oid.clone());
            MenuItem::new(
                SharedString::from(format!("refs.stash.send.{remote}")),
                label,
            )
            .on_click(show(
                &this,
                RefDialog::SendStash {
                    remote,
                    oid,
                    message: stash.message.clone(),
                },
            ))
        };
        let description = "For your other computers to get with Get Stashes";
        match remotes.as_slice() {
            [] => None,
            [remote] => Some(
                send(remote, format!("Send Stash to {remote}\u{2026}"))
                    .icon(LucideIcon::ArchiveArrowUp)
                    .description(description),
            ),
            many => Some(
                MenuItem::submenu(
                    "refs.stash.send",
                    "Send to Remote",
                    many.iter()
                        .map(|remote| send(remote, remote.clone()))
                        .collect::<Vec<_>>(),
                )
                .icon(LucideIcon::ArchiveArrowUp),
            ),
        }
    }

    /// Pushes a stash to `remote` for another computer to get.
    pub fn send_stash(&mut self, remote: String, oid: bonsai_git::Oid, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Send stash to {remote}"),
                move |repository, progress, cancel| {
                    repository.send_stash(&remote, &oid, Some(progress), Some(cancel))
                },
                cx,
            );
        });
    }

    /// Stores the stashes sent to `remote` that this clone hasn't had.
    pub fn get_stashes(&mut self, remote: String, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Get stashes from {remote}"),
                move |repository, progress, cancel| {
                    repository
                        .get_stashes(&remote, Some(progress), Some(cancel))
                        .map(|_| ())
                },
                cx,
            );
        });
    }

    /// Merges `remote`'s commit notes into yours.
    pub fn get_notes(&mut self, remote: String, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Get notes from {remote}"),
                move |repository, progress, cancel| match repository.get_notes(
                    &remote,
                    Some(progress),
                    Some(cancel),
                )? {
                    bonsai_git::NotesGot::NoneThere => Err(bonsai_git::Error::Refused(format!(
                        "{remote} has no commit notes yet."
                    ))),
                    _ => Ok(()),
                },
                cx,
            );
        });
    }

    /// Sends your commit notes to `remote`, with its own merged in first.
    pub fn send_notes(&mut self, remote: String, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Send notes to {remote}"),
                move |repository, progress, cancel| {
                    repository
                        .send_notes(&remote, Some(progress), Some(cancel))
                        .map(|_| ())
                },
                cx,
            );
        });
    }

    /// Deletes the stashes sent to `remote`; each computer keeps its own.
    pub fn remove_sent_stashes(&mut self, remote: String, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Remove sent stashes from {remote}"),
                move |repository, _, _| match repository.remove_sent_stashes(&remote)? {
                    0 => Err(bonsai_git::Error::Refused(format!(
                        "{remote} has no stashes you sent."
                    ))),
                    _ => Ok(()),
                },
                cx,
            );
        });
    }

    /// The current branch's name, or `None` when detached or unborn.
    fn current_branch(&self, cx: &gpui_kit::App) -> Option<String> {
        match &self.snapshot(cx)?.head {
            Head::Branch { name, oid: Some(_) } => Some(name.clone()),
            _ => None,
        }
    }

    /// Moves `branch` forward to its upstream without switching to it.
    pub fn fast_forward(&mut self, branch: String, cx: &mut Context<Self>) {
        self.run(
            format!("Fast-forward {branch}"),
            move |repository| repository.fast_forward_branch(&branch),
            cx,
        );
    }

    pub fn merge(&mut self, revision: String, cx: &mut Context<Self>) {
        self.merge_revisions(vec![revision], MergeMode::Default, false, cx);
    }

    /// Merges `revision` as the Integrate dialog's options say.
    fn merge_as_chosen(&mut self, revision: String, mode: MergeMode, cx: &mut Context<Self>) {
        let mut options = self.merge_options;
        options.no_commit &= mode == MergeMode::Default;
        self.merge_revisions_with(vec![revision], mode, false, options, cx);
    }

    /// Stages everything `revision` would merge in as one change, ready to
    /// commit, without recording a merge.
    pub fn squash_merge(&mut self, revision: String, cx: &mut Context<Self>) {
        self.merge_revisions(vec![revision], MergeMode::Squash, false, cx);
    }

    /// Merges `revisions` into the current branch, in one merge commit
    /// when there are several; `unrelated` joins unrelated histories.
    fn merge_revisions(
        &mut self,
        revisions: Vec<String>,
        mode: MergeMode,
        unrelated: bool,
        cx: &mut Context<Self>,
    ) {
        let options = bonsai_git::MergeOptions::default();
        self.merge_revisions_with(revisions, mode, unrelated, options, cx);
    }

    /// [`Self::merge_revisions`] with `options` on clashing lines and
    /// committing.
    fn merge_revisions_with(
        &mut self,
        revisions: Vec<String>,
        mode: MergeMode,
        unrelated: bool,
        options: bonsai_git::MergeOptions,
        cx: &mut Context<Self>,
    ) {
        let name = match (mode, revisions.as_slice()) {
            (MergeMode::Squash, [one]) => format!("Squash merge {one}"),
            (_, [one]) => format!("Merge {one}"),
            (_, many) => format!("Merge {}", list_names(many)),
        };
        if let Ok(mut slot) = self.unrelated.lock() {
            *slot = None;
        }
        let refused = self.unrelated.clone();
        self.run(
            name,
            move |repository| {
                let names: Vec<&str> = revisions.iter().map(String::as_str).collect();
                let result = repository
                    .merge_with(&names, mode, unrelated, options)
                    .map(|_| ());
                if let Err(bonsai_git::Error::Refused(message)) = &result
                    && message == bonsai_git::UNRELATED_HISTORIES
                    && let Ok(mut slot) = refused.lock()
                {
                    *slot = Some((revisions, mode, options));
                }
                result
            },
            cx,
        );
    }

    /// Whether the last merge can be tried again joining unrelated
    /// histories.
    #[must_use]
    pub fn can_merge_anyway(&self) -> bool {
        self.unrelated.lock().is_ok_and(|slot| slot.is_some())
    }

    /// Tries the last merge again, joining histories that share no commit.
    pub fn merge_anyway(&mut self, cx: &mut Context<Self>) {
        let retry = self.unrelated.lock().ok().and_then(|mut slot| slot.take());
        if let Some((revisions, mode, options)) = retry {
            self.merge_revisions_with(revisions, mode, true, options, cx);
        }
    }

    /// Opens Merge Branches with `revision` ticked: the other branches to
    /// merge into the current one alongside it.
    pub fn merge_several(&mut self, revision: Option<String>, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let current = self.current_branch(cx);
        let mut candidates: Vec<String> = snapshot
            .branches
            .iter()
            .map(|branch| branch.name.clone())
            .filter(|name| Some(name) != current.as_ref())
            .chain(
                snapshot
                    .remote_branches
                    .iter()
                    .filter(|branch| branch.name != "HEAD")
                    .map(|branch| format!("{}/{}", branch.remote, branch.name)),
            )
            .map(|name| self.branch_revision(&name, cx))
            .collect();
        if let Some(revision) = &revision
            && !candidates.contains(revision)
        {
            candidates.insert(0, revision.clone());
        }
        self.merge_chosen = revision.into_iter().collect();
        self.show(RefDialog::MergeSeveral { candidates }, cx);
    }

    /// Ticks or unticks `name` in Merge Branches.
    pub fn choose_for_merge(&mut self, name: &str, chosen: bool, cx: &mut Context<Self>) {
        self.merge_chosen.retain(|other| other != name);
        if chosen {
            self.merge_chosen.push(name.to_owned());
        }
        cx.notify();
    }

    /// Rebases the commits after `fork_point` onto `onto`, leaving out
    /// the old copies of commits `onto` rewrote.
    fn rebase_from_fork_point(
        &mut self,
        onto: String,
        fork_point: String,
        keep_merges: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let name = format!("Rebase onto {onto}");
        self.run(
            name,
            move |repository| {
                repository
                    .rebase_from_fork_point(&onto, &fork_point, keep_merges.unwrap_or(false))
                    .map(|_| ())
            },
            cx,
        );
    }

    /// Whether `revision`, once read for the Integrate dialog, was
    /// rewritten since the current branch started from it.
    fn rewrite_for(&self, revision: &str) -> Option<bonsai_git::UpstreamRewrite> {
        self.branch_merges
            .as_ref()
            .filter(|(counted, _)| counted == revision)
            .and(self.upstream_rewrite.clone())
    }

    /// The Integrate dialog's choice to leave out what a rewritten
    /// revision no longer has, with its hint, when it applies.
    fn rewrite_choice(&self, open: &RefDialog) -> Option<(String, String, bool)> {
        let RefDialog::Integrate { revision } = open else {
            return None;
        };
        if self.integrate_mode != IntegrateMode::Rebase {
            return None;
        }
        let rewrite = self.rewrite_for(revision)?;
        let count = rewrite.left_out.len();
        let label = match (count, rewrite.rewritten) {
            (1, true) => format!("Leave out 1 old commit of {revision}"),
            (_, true) => format!("Leave out {count} old commits of {revision}"),
            (1, false) => format!("Leave out 1 commit {revision} no longer has"),
            (_, false) => format!("Leave out {count} commits {revision} no longer has"),
        };
        let shown: Vec<String> = rewrite
            .left_out
            .iter()
            .take(3)
            .map(|summary| format!("\u{201c}{summary}\u{201d}"))
            .collect();
        let more = count.saturating_sub(shown.len());
        let names = if more > 0 {
            format!("{} and {more} more", shown.join(", "))
        } else {
            shown.join(", ")
        };
        let hint = if rewrite.rewritten {
            format!(
                "{revision} was rewritten since this branch started from it. {names} {} it no longer has; unchecked, {} replayed as this branch's own.",
                if count == 1 {
                    "is an old copy"
                } else {
                    "are old copies"
                },
                if count == 1 { "it's" } else { "they're" },
            )
        } else {
            let (object, subject) = if count == 1 {
                ("it", "it's")
            } else {
                ("them", "they're")
            };
            format!(
                "{names} {} on {revision} when this branch started from it, and {revision} has no new copy. Leave {object} out only if {revision} dropped {object} on purpose; keep {object} if {subject} this branch's own work.",
                if count == 1 { "was" } else { "were" },
            )
        };
        Some((label, hint, self.leave_out_rewritten))
    }

    /// Rebases onto `onto`, keeping merges as `keep_merges` says, or as
    /// suits the branch when it's `None`.
    /// With `reapply_copies`, it also replays the commits `onto` has copies
    /// of, so those `onto` changed or undid since are kept; `None` does
    /// whenever there are copies, which Git then leaves out when `onto`
    /// has all of them.
    pub fn rebase(
        &mut self,
        onto: String,
        keep_merges: Option<bool>,
        reapply_copies: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let name = format!("Rebase onto {onto}");
        self.run(
            name,
            move |repository| {
                let keep = match keep_merges {
                    Some(keep) => keep,
                    None => repository.branch_merges(&onto)?.keep_by_default(),
                };
                let reapply = match reapply_copies {
                    Some(reapply) => reapply,
                    // Unsure, replay them: Git still leaves out those
                    // `onto` has all of, and nothing is lost.
                    None => repository.rebase_leaves_out_copies(&onto).unwrap_or(true),
                };
                repository.rebase_with(&onto, keep, reapply).map(|_| ())
            },
            cx,
        );
    }

    /// Whether the Integrate dialog's rebase onto `revision` replays the
    /// commits it has copies of: as chosen, or when some of them weren't
    /// checked or still change something. `None` until the preview is
    /// ready, when the rebase decides for itself.
    fn reapply_copies_for(&self, revision: &str) -> Option<bool> {
        let preview = self
            .merge_preview
            .as_ref()
            .filter(|p| p.revision == revision)?;
        // Still checking, or Git can't preview, such as before 2.40.
        let Some(Ok(found)) = &preview.rebase else {
            return None;
        };
        if found.with_copies.is_none() {
            return Some(false);
        }
        Some(
            preview
                .reapply_copies
                .unwrap_or_else(|| reapply_by_default(found)),
        )
    }

    /// For a rebase in the Integrate dialog onto a revision that has copies
    /// of some of the branch's commits but changed or undid them since, or
    /// too many to check: the label and hint of the choice to replay them,
    /// and whether it's checked.
    fn copies_choice(&self, open: &RefDialog) -> Option<(String, String, bool)> {
        use std::fmt::Write as _;
        let RefDialog::Integrate { revision } = open else {
            return None;
        };
        // Leaving out a rewritten revision's old commits rebases from the
        // fork point, where nothing is left out as a copy.
        if self.integrate_mode != IntegrateMode::Rebase
            || (self.leave_out_rewritten && self.rewrite_for(revision).is_some())
        {
            return None;
        }
        let Some(RebaseOutlook::Ready(preview)) = self.rebase_outlook(revision) else {
            return None;
        };
        preview.with_copies.as_ref()?;
        let checked = self.reapply_copies_for(revision).unwrap_or(false);
        let changed: Vec<&bonsai_git::BranchCommit> = preview.changed_copies().collect();
        let unchecked = preview.unchecked_copies();
        let count = changed.len();
        if count == 0 {
            return Some((
                format!("Replay commits {revision} already has"),
                format!(
                    "{revision} has copies of {} of this branch's commits, too many to check one by one. Checked, they're replayed too, and Git leaves out any whose changes {revision} already has.",
                    preview.copies.len()
                ),
                checked,
            ));
        }
        let shown: Vec<String> = changed
            .iter()
            .take(3)
            .map(|c| format!("\u{201c}{}\u{201d}", c.summary))
            .collect();
        let more = count.saturating_sub(shown.len());
        let names = if more > 0 {
            format!("{} and {more} more", shown.join(", "))
        } else {
            shown.join(", ")
        };
        let label = if count == 1 {
            format!("Keep 1 commit {revision} undid or changed")
        } else {
            format!("Keep {count} commits {revision} undid or changed")
        };
        let (verb, object, subject, possessive) = if count == 1 {
            ("is", "it", "it's", "its")
        } else {
            ("are", "them", "they're", "their")
        };
        let mut hint = format!(
            "{names} {verb} on {revision} too, but {revision} undid or changed {object} since. Checked, {subject} replayed in place, as merging would keep {object}; unchecked, the rebase leaves {object} out and this branch loses {possessive} changes."
        );
        // In order, as the rebase replays them: alone, a copy can meet
        // conflicts that an earlier one settles.
        if let Some(stop) = stopping_copy(preview) {
            let _ = write!(
                hint,
                " Replaying \u{201c}{}\u{201d} stops for conflicts.",
                stop.summary
            );
        }
        match unchecked {
            0 => {}
            1 => {
                hint += " One more copy wasn't checked; replayed, Git keeps it if it still changes something.";
            }
            _ => {
                let _ = write!(
                    hint,
                    " Another {unchecked} copies weren't checked; replayed, Git keeps any that still change something."
                );
            }
        }
        Some((label, hint, checked))
    }

    pub fn reset(&mut self, target: String, mode: ResetMode, cx: &mut Context<Self>) {
        let name = format!("Reset to {target}");
        let hints = UndoHints {
            reset: Some(mode),
            // It throws away uncommitted changes; save them for undo.
            hard_reset_to: (mode == ResetMode::Hard).then(|| target.clone()),
            ..UndoHints::default()
        };
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                hints,
                move |repository| repository.reset(&target, mode),
                cx,
            );
        });
    }

    /// Merge, rebase and reset items for a revision other than HEAD.
    /// `branch` when `revision` names a branch, here or on a remote.
    fn integrate_items(&self, revision: &str, branch: bool, cx: &Context<Self>) -> Vec<MenuItem> {
        let Some(current) = self.current_branch(cx) else {
            return Vec::new();
        };
        if current == revision {
            return Vec::new();
        }
        let this = cx.entity().downgrade();
        let shown = revision.to_owned();
        let rev = if branch {
            self.branch_revision(revision, cx)
        } else {
            shown.clone()
        };
        let reset = vec![
            MenuItem::new("refs.reset.soft", "Soft: keep changes staged").on_click(with(&this, {
                let rev = rev.clone();
                move |view, _, cx| view.reset(rev.clone(), ResetMode::Soft, cx)
            })),
            MenuItem::new("refs.reset.mixed", "Mixed: keep changes unstaged").on_click(with(
                &this,
                {
                    let rev = rev.clone();
                    move |view, _, cx| view.reset(rev.clone(), ResetMode::Mixed, cx)
                },
            )),
            MenuItem::new("refs.reset.hard", "Hard: discard changes…").on_click(show(
                &this,
                RefDialog::ResetHard {
                    target: rev.clone(),
                },
            )),
        ];
        let mut items = vec![
            MenuItem::separator(),
            MenuItem::new("refs.compare", format!("Compare with {current}"))
                .icon(LucideIcon::GitCompareArrows)
                .on_click({
                    let this = this.clone();
                    let base = current.clone();
                    let head = rev.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, |_, cx| {
                            cx.emit(RefsEvent::Compare {
                                base: base.clone(),
                                head: head.clone(),
                            });
                        });
                    }
                }),
            outlook_badge(
                MenuItem::new("refs.merge", format!("Merge {shown} into {current}"))
                    .icon(LucideIcon::GitMerge),
                this.clone(),
                rev.clone(),
                |outlook| Some(outlook.badge(false)),
            )
            .on_click(with(&this, {
                let rev = rev.clone();
                move |view, _, cx| view.merge(rev.clone(), cx)
            })),
            outlook_badge(
                MenuItem::new(
                    "refs.squash-merge",
                    format!("Squash Merge {shown} into {current}"),
                )
                .icon(LucideIcon::Combine),
                this.clone(),
                rev.clone(),
                |outlook| Some(outlook.badge(true)),
            )
            .on_click(with(&this, {
                let rev = rev.clone();
                move |view, _, cx| view.squash_merge(rev.clone(), cx)
            })),
            MenuItem::new("refs.merge-options", "Merge with Options…")
                .icon(LucideIcon::SlidersHorizontal)
                .description("Take one side's lines, ignore spacing, or review first")
                .on_click(with(&this, {
                    let rev = rev.clone();
                    move |view, _, cx| view.merge_with_options(rev.clone(), cx)
                })),
            MenuItem::new(
                "refs.merge-several",
                format!("Merge with Other Branches into {current}…"),
            )
            .icon(LucideIcon::GitMerge)
            .description("One merge commit for several branches")
            .on_click(with(&this, {
                let rev = rev.clone();
                move |view, _, cx| view.merge_several(Some(rev.clone()), cx)
            })),
            rebase_badge(
                MenuItem::new("refs.rebase", format!("Rebase {current} onto {shown}"))
                    .icon(LucideIcon::GitPullRequestArrow),
                this.clone(),
                rev.clone(),
            )
            .on_click(with(&this, {
                let rev = rev.clone();
                move |view, _, cx| view.rebase_unless_rewritten(rev.clone(), cx)
            })),
        ];
        // The other way round, for a local branch: no checkout needed.
        if branch && self.lookups.local_branches.contains(&shown) {
            let old_git =
                self.model.read(cx).repository().git().version() < bonsai_git::PICK_ONTO_SINCE;
            items.push(
                MenuItem::new(
                    "refs.rebase-elsewhere",
                    format!("Rebase {shown} onto {current}"),
                )
                .icon(LucideIcon::GitBranch)
                .description(if old_git {
                    "Needs Git 2.40 or later"
                } else {
                    "Without switching to it; stops before any conflict"
                })
                .disabled(old_git)
                .on_click(with(&this, {
                    let (rev, current) = (shown.clone(), current.clone());
                    move |view, _, cx| view.rebase_elsewhere(rev.clone(), current.clone(), cx)
                })),
            );
        }
        items.push(
            MenuItem::submenu("refs.reset", format!("Reset {current} to {shown}"), reset)
                .icon(LucideIcon::RotateCcw),
        );
        items
    }

    /// Rebases `branch`, which isn't checked out, onto `onto` without
    /// switching to it. A conflict leaves it as it was, and says where.
    fn rebase_elsewhere(&mut self, branch: String, onto: String, cx: &mut Context<Self>) {
        let name = format!("Rebase {branch} onto {onto}");
        self.run(
            name,
            // The branch, not a tag of the same name.
            move |repository| match repository
                .rebase_elsewhere(&branch, &format!("refs/heads/{onto}"))?
            {
                bonsai_git::RebasedElsewhere::UpToDate => Err(bonsai_git::Error::Refused(format!(
                    "{branch} already sits on {onto}, so there's nothing to rebase."
                ))),
                bonsai_git::RebasedElsewhere::Done { .. } => Ok(()),
                bonsai_git::RebasedElsewhere::Conflicts {
                    position,
                    total,
                    summary,
                    files,
                    ..
                } => Err(bonsai_git::Error::Refused(format!(
                    "Commit {position} of {total}, “{summary}”, would conflict in {} once replayed onto {onto}. {branch} didn't change: switch to it and rebase there to resolve the conflicts.",
                    file_list(&files)
                ))),
            },
            cx,
        );
    }

    fn run(
        &self,
        name: String,
        operation: impl FnOnce(&bonsai_git::Repository) -> bonsai_git::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.model
            .update(cx, |model, cx| model.run(name, operation, cx));
    }

    /// Whether a branch called `name` exists here or on a remote: pushing
    /// a new branch under a remote branch's name would add to that one.
    fn branch_taken(&self, name: &str) -> bool {
        self.lookups.local_branches.contains(name)
            || self
                .lookups
                .remotes
                .iter()
                .any(|remote| remote.branches.iter().any(|(branch, _)| branch == name))
    }

    fn name_value(&self, cx: &gpui_kit::App) -> String {
        self.inputs
            .as_ref()
            .map_or_default(|i| i.name.read(cx).value().trim().to_owned())
    }

    /// Edit Submodule's branch; `None` when left empty, to follow the
    /// remote's default branch.
    fn submodule_branch_value(&self, cx: &gpui_kit::App) -> Option<String> {
        self.inputs
            .as_ref()
            .map(|i| i.subtree_branch.read(cx).value().trim().to_owned())
            .filter(|branch| !branch.is_empty())
    }

    fn url_value(&self, cx: &gpui_kit::App) -> String {
        self.inputs
            .as_ref()
            .map_or_default(|i| i.url.read(cx).value().trim().to_owned())
    }

    /// Edit URL's push URL; `None` when left empty, so pushes use the
    /// fetch URL.
    fn push_url_value(&self, cx: &gpui_kit::App) -> Option<String> {
        // The same as the URL means none, so `pushInsteadOf` still applies.
        let url = self.url_value(cx);
        self.inputs
            .as_ref()
            .map(|i| i.push_url.read(cx).value().trim().to_owned())
            .filter(|push| !push.is_empty() && *push != url)
    }

    fn can_confirm(&self, cx: &gpui_kit::App) -> bool {
        match &self.dialog {
            Some(RefDialog::AddRemote) => {
                is_valid_ref_name(&self.name_value(cx)) && !self.url_value(cx).is_empty()
            }
            Some(RefDialog::EditRemoteUrl { url, push_url, .. }) => {
                let new = self.url_value(cx);
                let new_push = self.push_url_value(cx);
                let url_changed = new != *url;
                let push_changed = new_push.as_deref() != push_url.as_deref();
                // A remote may have no URL of its own (one from
                // `insteadOf`), so only a changed one has to be filled in.
                (url_changed && !new.is_empty() || !url_changed && push_changed)
                    && !new.starts_with('-')
                    && !new_push.as_deref().is_some_and(|p| p.starts_with('-'))
            }
            Some(
                RefDialog::CreateBranch { .. }
                | RefDialog::CreateTag { .. }
                | RefDialog::StashBranch { .. },
            ) => is_valid_ref_name(&self.name_value(cx)),
            Some(RefDialog::PullFromHere { .. }) => {
                let name = self.name_value(cx);
                is_valid_ref_name(&name) && !self.branch_taken(&name)
            }
            Some(RefDialog::RenameBranch { name } | RefDialog::RenameRemote { name }) => {
                let new = self.name_value(cx);
                is_valid_ref_name(&new) && new != *name
            }
            Some(RefDialog::RewordLater { message, .. }) => {
                let new = self.message_value(cx);
                !new.is_empty() && new != message.trim()
            }
            Some(RefDialog::MovePath { .. }) => self.move_problem(cx).is_none(),
            Some(RefDialog::RenameStash { message, .. }) => {
                let new = self.stash_message_value(cx);
                !new.is_empty() && new != bonsai_git::stash_title(message)
            }
            Some(RefDialog::AddWorktree { .. }) => self.worktree_problem(cx).is_none(),
            Some(RefDialog::MergeSeveral { .. }) => !self.merge_chosen.is_empty(),
            Some(RefDialog::FetchBranches { .. }) => self.fetch_choice_changed(),
            Some(RefDialog::Subtrees) => {
                matches!(self.subtrees, Some(Ok(_))) && self.subtree_problem(cx).is_none()
            }
            Some(RefDialog::AddSubmodule) => self.submodule_problem(cx).is_none(),
            Some(RefDialog::EditSubmodule { url, branch, .. }) => {
                let new = self.url_value(cx);
                let new_branch = self.submodule_branch_value(cx);
                // "." follows the branch of the same name as this one's.
                let branch_ok = new_branch
                    .as_deref()
                    .is_none_or(|b| b == "." || is_valid_ref_name(b));
                (new == *url || !new.is_empty() && !new.starts_with('-'))
                    && branch_ok
                    && (new != *url || new_branch != *branch)
            }
            Some(RefDialog::CheckTag { .. }) => {
                matches!(&self.tag_check, Some(Ok(check)) if check.commit.is_some())
            }
            Some(RefDialog::JoinHistories { .. }) => matches!(self.join_plan, Some(Ok(_))),
            Some(RefDialog::CopyToRemote { .. }) => matches!(
                &self.copy_plan,
                Some(Ok(plan)) if plan.branch_count() + plan.tags.len() > 0
            ),
            Some(RefDialog::ReplaceRemoteTag { .. }) => {
                matches!(&self.remote_tag, Some(Ok(tag)) if tag.theirs.as_deref() != Some(tag.ours.as_str()))
            }
            Some(RefDialog::SyncTags { remote }) => {
                matches!(self.loaded_tag_sync(remote), Some(Ok(sync)) if !sync.only_here.is_empty() || !sync.only_there.is_empty())
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Where the Add Submodule dialog puts the submodule: the folder typed,
    /// or one named after the repository.
    fn submodule_path(&self, cx: &gpui_kit::App) -> PathBuf {
        let typed = self.inputs.as_ref().map_or_default(|i| {
            i.folder
                .read(cx)
                .value()
                .trim()
                .trim_matches('/')
                .to_owned()
        });
        if !typed.is_empty() {
            return PathBuf::from(typed);
        }
        PathBuf::from(submodule_folder(&self.url_value(cx)))
    }

    /// Why the Add Submodule dialog can't add yet: empty when nothing is
    /// typed.
    fn submodule_problem(&self, cx: &gpui_kit::App) -> Option<String> {
        if self.url_value(cx).is_empty() {
            return Some(String::new());
        }
        let path = self.submodule_path(cx);
        if path.as_os_str().is_empty() || path.is_absolute() || path.starts_with("..") {
            return Some("Pick a folder inside this repository.".to_owned());
        }
        if self.root(cx).join(&path).exists() {
            return Some(format!("{} already exists.", path.display()));
        }
        None
    }

    /// Runs a submodule command that may clone or fetch.
    fn run_submodules(
        &mut self,
        name: String,
        operation: impl FnOnce(&bonsai_git::Repository) -> bonsai_git::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.model.update(cx, |model, cx| {
            model.run_network(name, move |repository, _, _| operation(repository), cx);
        });
    }

    fn submodule_menu(&self, submodule: &Submodule, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let path = submodule.path.clone();
        let absolute = self.root(cx).join(&path);
        let initialized = submodule.state != SubmoduleState::NotInitialized;
        let label = path.display().to_string();
        let mut items = Vec::new();
        if initialized {
            items.push(
                MenuItem::new("refs.submodule.open", "Open in Tab")
                    .icon(LucideIcon::AppWindow)
                    .on_click(with(&this, {
                        let absolute = absolute.clone();
                        move |_, _, cx| cx.emit(RefsEvent::OpenRepository(absolute.clone()))
                    })),
            );
        }
        items.push(
            MenuItem::new(
                "refs.submodule.update",
                if initialized {
                    "Check Out Recorded Commit"
                } else {
                    "Clone"
                },
            )
            .icon(LucideIcon::RefreshCw)
            .disabled(submodule.state == SubmoduleState::UpToDate)
            .on_click(with(&this, {
                let path = path.clone();
                let label = label.clone();
                move |view, _, cx| {
                    let path = path.clone();
                    view.run_submodules(
                        format!("Update submodule {label}"),
                        move |repository| repository.update_submodules(&[path]),
                        cx,
                    );
                }
            })),
        );
        items.push(
            MenuItem::new("refs.submodule.latest", "Update to Latest from Remote")
                .icon(LucideIcon::CloudDownload)
                .on_click(with(&this, {
                    let path = path.clone();
                    let label = label.clone();
                    move |view, _, cx| {
                        let path = path.clone();
                        view.run_submodules(
                            format!("Update submodule {label} to latest"),
                            move |repository| repository.update_submodules_remote(&[path]),
                            cx,
                        );
                    }
                })),
        );
        items.push(MenuItem::separator());
        if initialized {
            items.push(
                MenuItem::new("refs.submodule.reveal", "Show in Finder")
                    .icon(LucideIcon::FolderOpen)
                    .on_click(move |_, _, cx| cx.reveal_path(&absolute)),
            );
        }
        items.push(
            MenuItem::new("refs.submodule.edit", "Edit URL and Branch…")
                .icon(LucideIcon::Link)
                .on_click(show(
                    &this,
                    RefDialog::EditSubmodule {
                        path: path.clone(),
                        url: submodule.url.clone().unwrap_or_default(),
                        branch: submodule.branch.clone(),
                    },
                )),
        );
        // Only when it differs, or can't be compared here: a relative URL
        // is resolved against this repository's remote.
        let moved = submodule.url.as_deref().is_some_and(|url| {
            url.starts_with("./")
                || url.starts_with("../")
                || submodule.local_url.as_deref() != Some(url)
        });
        // Set up (`submodule init`) is enough, cloned or not: a clone
        // would use the old URL.
        if submodule.local_url.is_some() && moved {
            items.push(
                MenuItem::new("refs.submodule.sync", "Use URL from .gitmodules")
                    .icon(LucideIcon::RefreshCcw)
                    .description("After a pull changed where it is cloned from")
                    .on_click(with(&this, {
                        let path = path.clone();
                        let label = label.clone();
                        move |view, _, cx| {
                            let path = path.clone();
                            view.run(
                                format!("Sync the URL of submodule {label}"),
                                move |repository| repository.sync_submodule_urls(&[path]),
                                cx,
                            );
                        }
                    })),
            );
        }
        if let Some(url) = submodule.url.clone() {
            items.push(
                MenuItem::new("refs.submodule.copy", "Copy URL")
                    .icon(LucideIcon::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    }),
            );
        }
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("refs.submodule.remove", "Remove…")
                .icon(LucideIcon::Trash)
                .on_click(show(&this, RefDialog::RemoveSubmodule { path })),
        );
        items
    }

    /// Why the Add Worktree dialog can't create its worktree yet.
    /// Why the Move dialog's path won't do, or an empty string while it's
    /// still the old path.
    fn move_problem(&self, cx: &gpui_kit::App) -> Option<String> {
        let Some(RefDialog::MovePath { from }) = &self.dialog else {
            return None;
        };
        let to = std::path::PathBuf::from(self.name_value(cx));
        if to == *from {
            return Some(String::new());
        }
        if let Some(problem) = bonsai_git::move_problem(from, &to) {
            return Some(problem);
        }
        let root = self.model.read(cx).repository().root();
        let taken = std::fs::symlink_metadata(root.join(&to)).is_ok();
        let case_only =
            from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase();
        (taken && !case_only).then(|| format!("{} already exists.", to.display()))
    }

    fn worktree_problem(&self, cx: &gpui_kit::App) -> Option<String> {
        let name = self.name_value(cx);
        if !is_valid_ref_name(&name) {
            return Some(String::new());
        }
        let snapshot = self.snapshot(cx)?;
        let root = canonical(&self.root(cx));
        if let Some(worktree) = snapshot
            .worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some(name.as_str()))
        {
            return Some(if canonical(&worktree.path) == root {
                format!("{name} is checked out here. Pick another branch or a new name.")
            } else {
                format!(
                    "{name} is already checked out in {}.",
                    worktree.path.display()
                )
            });
        }
        let folder = self.worktree_folder(cx);
        let taken = std::fs::read_dir(&folder).is_ok_and(|mut entries| entries.next().is_some())
            || folder.is_file();
        taken.then(|| format!("{} already exists and isn't empty.", folder.display()))
    }

    /// Runs the open dialog's action.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_confirm(cx) {
            return;
        }
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.handle.close(window, cx);
        let value = self.name_value(cx);
        match dialog {
            RefDialog::CreateBranch { start } => {
                let checkout = self.checkout_new;
                let history = self.new_history;
                let label = match history {
                    NewHistory::Continue => format!("Create branch {value}"),
                    NewHistory::Empty | NewHistory::KeepFiles => {
                        format!("Create branch {value} with no history")
                    }
                };
                self.run(
                    label,
                    move |repository| match history {
                        NewHistory::Continue => {
                            repository.create_branch(&value, start.as_deref(), checkout)
                        }
                        NewHistory::Empty => repository.create_orphan_branch(&value, false),
                        NewHistory::KeepFiles => repository.create_orphan_branch(&value, true),
                    },
                    cx,
                );
            }
            RefDialog::PullFromHere { start, summary } => {
                let label: SharedString = format!("Create branch {value}").into();
                self.pull_after = Some((label.clone(), value.clone(), summary));
                let branch = value;
                self.run(
                    label.to_string(),
                    move |repository| repository.create_branch(&branch, Some(&start), false),
                    cx,
                );
            }
            RefDialog::StashBranch { index, oid, .. } => self.run(
                format!("Create branch {value} from stash"),
                move |repository| repository.stash_branch(&value, index, &oid),
                cx,
            ),
            RefDialog::RewordLater { oid, message } => {
                let text = self.message_value(cx);
                self.run(
                    format!(
                        "Commit a new message for \u{201c}{}\u{201d}",
                        message.lines().next().unwrap_or_default()
                    ),
                    move |repository| repository.reword_later(&oid, &text).map(drop),
                    cx,
                );
            }
            RefDialog::DescribeBranch { name } => {
                let text = self
                    .inputs
                    .as_ref()
                    .map_or_default(|i| i.message.read(cx).value().trim().to_owned());
                self.run(
                    format!("Describe branch {name}"),
                    move |repository| repository.set_branch_description(&name, &text),
                    cx,
                );
            }
            RefDialog::RenameBranch { name } => self.run(
                format!("Rename branch {name} to {value}"),
                move |repository| repository.rename_branch(&name, &value),
                cx,
            ),
            RefDialog::DeleteBranch { name, unmerged } => self.delete_branch(name, unmerged, cx),
            RefDialog::CreateTag { target } => {
                let message = self
                    .inputs
                    .as_ref()
                    .map(|i| i.message.read(cx).value().trim().to_owned())
                    .filter(|m| !m.is_empty());
                self.run(
                    format!("Create tag {value}"),
                    move |repository| {
                        repository.create_tag(&value, target.as_deref(), message.as_deref())
                    },
                    cx,
                );
            }
            RefDialog::DeleteTag { name } => self.run(
                format!("Delete tag {name}"),
                move |repository| repository.delete_tag(&name),
                cx,
            ),
            RefDialog::CheckoutBlocked { target, .. } => self.stash_and_checkout(target, cx),
            RefDialog::StashChanges => {
                let message = self
                    .inputs
                    .as_ref()
                    .map_or_default(|i| i.stash_message.read(cx).value().trim().to_owned());
                let options = self.stash_options;
                if options.only_staged && !self.only_staged_offered(cx) {
                    // What's staged changed under the dialog; a full stash
                    // would take far more than was asked.
                    self.run(
                        "Stash staged changes".to_owned(),
                        |_| {
                            Err(bonsai_git::Error::Refused(
                                "Nothing is staged now, so nothing was stashed.".to_owned(),
                            ))
                        },
                        cx,
                    );
                    return;
                }
                let paths = std::mem::take(&mut self.stash_paths);
                let name = match paths.as_slice() {
                    _ if options.only_staged => "Stash staged changes".to_owned(),
                    [] => "Stash changes".to_owned(),
                    [path] => format!("Stash {}", path.display()),
                    _ => format!("Stash {} files", paths.len()),
                };
                self.run(
                    name,
                    move |repository| repository.stash_with(&message, options, &paths),
                    cx,
                );
            }
            RefDialog::RenameStash {
                index,
                oid,
                message,
            } => {
                let new = self.stash_message_value(cx);
                self.run(
                    format!("Rename stash {message}"),
                    move |repository| repository.stash_rename(index, &oid, &message, &new),
                    cx,
                );
            }
            RefDialog::DropStash {
                index,
                oid,
                message,
            } => self.run(
                format!("Drop stash {message}"),
                move |repository| repository.stash_drop(index, &oid),
                cx,
            ),
            RefDialog::ResetHard { target } => self.reset(target, ResetMode::Hard, cx),
            RefDialog::CopyToRemote { target, from } => {
                let from = from.filter(|_| self.copy_remote_only);
                let tags = self.copy_tags;
                self.model.update(cx, |model, cx| {
                    model.run_network(
                        format!("Copy everything to {target}"),
                        move |repository, progress, cancel| {
                            repository
                                .copy_to_remote(
                                    &target,
                                    from.as_deref(),
                                    tags,
                                    Some(progress),
                                    Some(cancel),
                                )
                                .map(drop)
                        },
                        cx,
                    );
                });
            }
            RefDialog::JoinHistories { root, earlier } => self.run(
                format!(
                    "Join history to {}",
                    crate::purge_sheet::short_ref(&earlier)
                ),
                move |repository| repository.join_histories(&root, &earlier).map(drop),
                cx,
            ),
            RefDialog::CheckTag { .. } => {
                if let Some(Ok(check)) = &self.tag_check
                    && let Some(oid) = check.commit.clone()
                {
                    cx.emit(RefsEvent::ShowInHistory(oid));
                }
            }
            RefDialog::Subtrees => {
                let (repository, branch, folder) = self.subtree_fields(cx);
                let (action, squash) = (self.subtree.action, self.subtree.squash);
                let name = match action {
                    bonsai_git::SubtreeAction::Add => format!("Add subtree {folder}"),
                    bonsai_git::SubtreeAction::Pull => format!("Pull subtree {folder}"),
                    bonsai_git::SubtreeAction::Push => format!("Push subtree {folder}"),
                };
                self.model.update(cx, |model, cx| {
                    model.run_network(
                        name,
                        move |git, progress, cancel| {
                            git.subtree(
                                action,
                                &folder,
                                &repository,
                                &branch,
                                squash,
                                Some(progress),
                                Some(cancel),
                            )
                        },
                        cx,
                    );
                });
            }
            RefDialog::FetchBranches { remote } => {
                let Some(Ok(scope)) = &self.fetch_scope else {
                    return;
                };
                // In the remote's order.
                let chosen: std::collections::HashSet<&String> = self.fetch_chosen.iter().collect();
                let branches: Option<Vec<String>> = (!self.fetch_all).then(|| {
                    scope
                        .available
                        .iter()
                        .filter(|branch| chosen.contains(branch))
                        .cloned()
                        .collect()
                });
                let remove_others = self.fetch_remove_others && scope.listed_by_remote;
                self.model.update(cx, |model, cx| {
                    model.run_network(
                        format!("Change the branches fetched from {remote}"),
                        move |repository, progress, cancel| {
                            repository.set_fetch_branches(
                                &remote,
                                branches.as_deref(),
                                remove_others,
                            )?;
                            repository.fetch(Some(&remote), true, Some(progress), Some(cancel))
                        },
                        cx,
                    );
                });
            }
            RefDialog::MergeSeveral { candidates } => {
                // In the list's order, so the merge commit's parents read
                // as the sidebar does.
                let chosen: Vec<String> = candidates
                    .into_iter()
                    .filter(|name| self.merge_chosen.contains(name))
                    .collect();
                self.merge_revisions(chosen, MergeMode::Default, false, cx);
            }
            RefDialog::Integrate { revision } => match self.integrate_mode {
                IntegrateMode::Merge => self.merge_as_chosen(revision, MergeMode::Default, cx),
                IntegrateMode::SquashMerge => {
                    self.merge_as_chosen(revision, MergeMode::Squash, cx);
                }
                IntegrateMode::Rebase => {
                    let keep = self.keep_merges_for(&revision);
                    if let Some(rewrite) = self
                        .rewrite_for(&revision)
                        .filter(|_| self.leave_out_rewritten)
                    {
                        self.rebase_from_fork_point(revision, rewrite.fork_point, keep, cx);
                    } else {
                        let reapply = self.reapply_copies_for(&revision);
                        self.rebase(revision, keep, reapply, cx);
                    }
                }
            },
            RefDialog::AddRemote => {
                let url = self.url_value(cx);
                self.run(
                    format!("Add remote {value}"),
                    move |repository| repository.add_remote(&value, &url),
                    cx,
                );
            }
            RefDialog::EditRemoteUrl {
                name,
                url: old_url,
                push_url: old_push_url,
                ..
            } => {
                let url = self.url_value(cx);
                let push_url = self.push_url_value(cx);
                let (url_changed, push_changed) = (url != old_url, push_url != old_push_url);
                let what = match (url_changed, push_changed) {
                    (true, false) => "URL",
                    (false, true) => "push URL",
                    _ => "URLs",
                };
                self.run(
                    format!("Change the {what} of {name}"),
                    move |repository| {
                        // The push URL first: it is the one that can be
                        // refused, and then nothing has changed.
                        if push_changed {
                            repository.set_remote_push_url(&name, push_url.as_deref())?;
                        }
                        if url_changed {
                            repository.set_remote_url(&name, &url)?;
                        }
                        Ok(())
                    },
                    cx,
                );
            }
            RefDialog::MovePath { from } => self.run(
                format!("Move {} to {value}", from.display()),
                move |repository| repository.move_path(&from, std::path::Path::new(&value)),
                cx,
            ),
            RefDialog::RenameRemote { name } => self.run(
                format!("Rename remote {name} to {value}"),
                move |repository| repository.rename_remote(&name, &value),
                cx,
            ),
            RefDialog::RemoveRemote { name } => self.run(
                format!("Remove remote {name}"),
                move |repository| repository.remove_remote(&name),
                cx,
            ),
            RefDialog::SendStash { remote, oid, .. } => self.send_stash(remote, oid, cx),
            RefDialog::RemoveSentStashes { remote } => self.remove_sent_stashes(remote, cx),
            RefDialog::AddWorktree { .. } => {
                let folder = self.worktree_folder(cx);
                let exists = self
                    .snapshot(cx)
                    .is_some_and(|s| s.branches.iter().any(|b| b.name == value));
                let what = if exists {
                    NewWorktree::Branch(value.clone())
                } else {
                    NewWorktree::NewBranch {
                        name: value.clone(),
                        start: None,
                    }
                };
                if let Ok(mut slot) = self.open_after.lock() {
                    *slot = Some(folder.clone());
                }
                // No undo: the new branch is checked out in the new folder.
                self.model.update(cx, |model, cx| {
                    model.run_read_only(
                        format!("Create worktree for {value}"),
                        move |repository| repository.add_worktree(&folder, &what),
                        cx,
                    );
                });
            }
            RefDialog::RemoveWorktree { path, dirty } => self.remove_worktree(path, dirty, cx),
            RefDialog::AddSubmodule => {
                let url = self.url_value(cx);
                let path = self.submodule_path(cx);
                self.run_submodules(
                    format!("Add submodule {}", path.display()),
                    move |repository| repository.add_submodule(&url, &path),
                    cx,
                );
            }
            RefDialog::RemoveSubmodule { path } => self.run(
                format!("Remove submodule {}", path.display()),
                move |repository| repository.remove_submodule(&path),
                cx,
            ),
            RefDialog::EditSubmodule {
                path,
                url: old_url,
                branch: old_branch,
            } => {
                let url = self.url_value(cx);
                let branch = self.submodule_branch_value(cx);
                let url = (url != old_url).then_some(url);
                let branch = (branch != old_branch).then_some(branch);
                self.run(
                    format!("Change submodule {}", path.display()),
                    move |repository| {
                        if let Some(url) = url {
                            repository.set_submodule_url(&path, &url)?;
                        }
                        if let Some(branch) = branch {
                            repository.set_submodule_branch(&path, branch.as_deref())?;
                        }
                        Ok(())
                    },
                    cx,
                );
            }
            RefDialog::SyncTags { remote } => {
                if let Some(Ok(sync)) = self.loaded_tag_sync(&remote).cloned() {
                    self.model.update(cx, |model, cx| {
                        model.run_network(
                            format!("Sync tags with {remote}"),
                            move |repository, _, _| {
                                repository.sync_tags(&remote, &sync.only_here, &sync.only_there)
                            },
                            cx,
                        );
                    });
                }
            }
            RefDialog::DeleteRemoteBranch { remote, branch } => {
                self.model.update(cx, |model, cx| {
                    model.run_network(
                        format!("Delete {branch} on {remote}"),
                        move |repository, _, _| repository.delete_remote_branch(&remote, &branch),
                        cx,
                    );
                });
            }
            RefDialog::DeleteRemoteTag { remote, name } => {
                self.model.update(cx, |model, cx| {
                    model.run_network(
                        format!("Delete tag {name} on {remote}"),
                        move |repository, _, _| repository.delete_remote_tag(&remote, &name),
                        cx,
                    );
                });
            }
            RefDialog::ReplaceRemoteTag { remote, name } => {
                let Some(Ok(seen)) = self.remote_tag.clone() else {
                    return;
                };
                self.model.update(cx, |model, cx| {
                    model.run_network(
                        format!("Replace tag {name} on {remote}"),
                        move |repository, _, _| {
                            repository.replace_remote_tag(&remote, &name, seen.theirs.as_deref())
                        },
                        cx,
                    );
                });
            }
        }
    }

    /// The message field, trimmed.
    fn message_value(&self, cx: &gpui_kit::App) -> String {
        self.inputs
            .as_ref()
            .map_or_default(|i| i.message.read(cx).value().trim().to_owned())
    }

    /// The stash message field, trimmed.
    fn stash_message_value(&self, cx: &gpui_kit::App) -> String {
        self.inputs
            .as_ref()
            .map_or_default(|i| i.stash_message.read(cx).value().trim().to_owned())
    }

    /// Prepares the inputs when a dialog opens.
    fn prepare_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inputs) = &self.inputs else {
            return;
        };
        let initial_push_url = match &self.dialog {
            Some(RefDialog::EditRemoteUrl { push_url, .. }) => push_url.clone().unwrap_or_default(),
            _ => String::new(),
        };
        let (initial, initial_url) = match &self.dialog {
            Some(RefDialog::RenameBranch { name } | RefDialog::RenameRemote { name }) => {
                (name.clone(), String::new())
            }
            Some(RefDialog::EditRemoteUrl { url, .. } | RefDialog::EditSubmodule { url, .. }) => {
                (String::new(), url.clone())
            }
            Some(RefDialog::MovePath { from }) => {
                (from.to_string_lossy().into_owned(), String::new())
            }
            Some(RefDialog::AddWorktree {
                branch: Some(branch),
            }) => (branch.clone(), String::new()),
            Some(RefDialog::PullFromHere { summary, .. }) => {
                (branch_name_from_title(summary, 50), String::new())
            }
            _ => (String::new(), String::new()),
        };
        inputs.push_url.update(cx, |input, cx| {
            input.set_value(initial_push_url, window, cx);
        });
        for input in [
            &inputs.folder,
            &inputs.subtree_repository,
            &inputs.subtree_branch,
            &inputs.subtree_folder,
        ] {
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        if let Some(RefDialog::EditSubmodule {
            branch: Some(branch),
            ..
        }) = &self.dialog
        {
            let branch = branch.clone();
            inputs
                .subtree_branch
                .update(cx, |input, cx| input.set_value(branch, window, cx));
        }
        let edit_url = matches!(
            self.dialog,
            Some(
                RefDialog::EditRemoteUrl { .. }
                    | RefDialog::AddSubmodule
                    | RefDialog::EditSubmodule { .. }
            )
        );
        let (name, url, message) = (
            inputs.name.clone(),
            inputs.url.clone(),
            inputs.message.clone(),
        );
        name.update(cx, |input, cx| input.set_value(initial, window, cx));
        url.update(cx, |input, cx| input.set_value(initial_url, window, cx));
        // A field takes focus only once it is on screen, which is the next
        // frame for a dialog that is just opening. A dialog without one
        // keeps the keyboard itself: on a field that isn't shown, Escape
        // wouldn't close it.
        let named = self.dialog.as_ref().is_some_and(RefDialog::has_name);
        if edit_url || named {
            let first = if edit_url { url } else { name };
            window.on_next_frame(move |window, cx| {
                first.update(cx, |input, cx| input.focus(window, cx));
                window.refresh();
            });
        }
        let description = match &self.dialog {
            Some(RefDialog::DescribeBranch { name }) => self
                .snapshot(cx)
                .and_then(|snapshot| snapshot.descriptions.get(name).cloned()),
            Some(RefDialog::RewordLater { message, .. }) => Some(message.clone()),
            _ => None,
        };
        let rewording = matches!(self.dialog, Some(RefDialog::RewordLater { .. }));
        let focus_message =
            description.is_some() || matches!(self.dialog, Some(RefDialog::DescribeBranch { .. }));
        message.update(cx, |input, cx| {
            input.set_value(description.unwrap_or_default(), window, cx);
            input.set_placeholder(
                if rewording {
                    "Commit message"
                } else if focus_message {
                    "What this branch is for"
                } else {
                    "Message (optional; makes an annotated tag)"
                },
                window,
                cx,
            );
        });
        if focus_message {
            // The text area takes focus once it is on screen.
            window.on_next_frame(move |window, cx| {
                message.update(cx, |input, cx| input.focus(window, cx));
                window.refresh();
            });
        }
        if let Some(RefDialog::StashChanges | RefDialog::RenameStash { .. }) = &self.dialog {
            let current = match &self.dialog {
                Some(RefDialog::RenameStash { message, .. }) => {
                    bonsai_git::stash_title(message).to_owned()
                }
                _ => String::new(),
            };
            let stash = inputs.stash_message.clone();
            stash.update(cx, |input, cx| input.set_value(current, window, cx));
            // The field takes focus once it is on screen.
            window.on_next_frame(move |window, cx| {
                stash.update(cx, |input, cx| input.focus(window, cx));
                window.refresh();
            });
        }
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.is_some() {
            return;
        }
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("Message (optional; makes an annotated tag)")
        });
        let url = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://github.com/owner/repository.git")
        });
        let stash_message =
            cx.new(|cx| InputState::new(window, cx).placeholder("Message (optional)"));
        let folder = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Folder (optional; defaults to the path below)")
        });
        let subtree_repository = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Repository: a URL, or a remote such as origin")
        });
        let subtree_branch =
            cx.new(|cx| InputState::new(window, cx).placeholder("Branch, such as main"));
        let subtree_folder = cx.new(|cx| InputState::new(window, cx).placeholder("Folder"));
        let push_url =
            cx.new(|cx| InputState::new(window, cx).placeholder("Same as the fetch URL"));
        let subscriptions = [
            &name,
            &url,
            &push_url,
            &stash_message,
            &folder,
            &subtree_repository,
            &subtree_branch,
            &subtree_folder,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.confirm(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            })
        })
        .collect();
        self.inputs = Some(Inputs {
            name,
            url,
            push_url,
            message,
            stash_message,
            folder,
            subtree_repository,
            subtree_branch,
            subtree_folder,
            _subscriptions: subscriptions,
        });
    }

    /// "Export Files…" for a branch or tag: `rev` is its full ref name.
    fn export_item(id: &'static str, rev: String, name: &str, cx: &Context<Self>) -> MenuItem {
        let this = cx.entity().downgrade();
        let name = name.to_owned();
        MenuItem::new(id, "Export Files…")
            .icon(LucideIcon::FileArchive)
            .on_click(move |_, _, cx| {
                let Some(model) = this.upgrade().map(|this| this.read(cx).model.clone()) else {
                    return;
                };
                crate::history::export_files(&model, rev.clone(), &name, cx);
            })
    }

    /// "Show in History" for a ref pointing at `oid`.
    fn history_item(oid: Oid, cx: &Context<Self>) -> MenuItem {
        let this = cx.entity().downgrade();
        MenuItem::new("refs.show-in-history", "Show in History")
            .icon(LucideIcon::GitGraph)
            .on_click(move |_, _, cx| {
                let _ = this.update(cx, |_, cx| cx.emit(RefsEvent::ShowInHistory(oid.clone())));
            })
    }

    /// "Where It Has Been" for a branch or remote branch: its reflog.
    fn reflog_item(full_ref: String, cx: &Context<Self>) -> MenuItem {
        let this = cx.entity().downgrade();
        MenuItem::new("refs.reflog", "Where It Has Been")
            .icon(LucideIcon::ArchiveArrowUp)
            .description("Every commit, reset, fetch and push that moved it")
            .on_click(move |_, _, cx| {
                let _ = this.update(cx, |_, cx| cx.emit(RefsEvent::ShowReflog(full_ref.clone())));
            })
    }

    /// "Hide in History" for a branch or tag (`full_ref`), or "Unhide"
    /// once hidden: All Branches leaves hidden refs out of the graph.
    fn hide_item(&self, full_ref: String, snapshot: &Snapshot) -> MenuItem {
        let hidden = snapshot.hidden.contains(&full_ref);
        let model = self.model.clone();
        let short = full_ref
            .split_once('/')
            .and_then(|(_, rest)| rest.split_once('/'))
            .map_or(full_ref.as_str(), |(_, name)| name)
            .to_owned();
        MenuItem::new(
            "refs.hide",
            if hidden {
                "Unhide in History"
            } else {
                "Hide in History"
            },
        )
        .icon(if hidden {
            LucideIcon::Eye
        } else {
            LucideIcon::EyeOff
        })
        .description(if hidden {
            "Back in All Branches"
        } else {
            "Leave it out of All Branches"
        })
        .on_click(move |_, _, cx| {
            let full_ref = full_ref.clone();
            let name = if hidden {
                format!("Unhide {short}")
            } else {
                format!("Hide {short}")
            };
            model.update(cx, |model, cx| {
                model.run(
                    name,
                    move |repository| repository.set_hidden(&full_ref, !hidden),
                    cx,
                );
            });
        })
    }

    fn local_menu(
        &self,
        branch: &Branch,
        snapshot: &Snapshot,
        cx: &Context<Self>,
    ) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let name = branch.name.clone();
        // Most used first: switch and branch off, then bring work across,
        // then how the branch shows and tracks, then edits, delete last.
        let mut items = Vec::new();
        let mut shown = vec![
            Self::history_item(branch.oid.clone(), cx),
            Self::reflog_item(format!("refs/heads/{name}"), cx),
        ];
        // The current branch always shows: HEAD reaches it.
        if !branch.is_head {
            shown.push(self.hide_item(format!("refs/heads/{name}"), snapshot));
        }
        let elsewhere = self.worktree_of(&name, snapshot).map(|w| w.path.clone());
        if let Some(path) = elsewhere.clone() {
            items.push(
                MenuItem::new("refs.open-worktree", "Open Its Worktree")
                    .icon(LucideIcon::FolderGit2)
                    .on_click(with(&this, move |_, _, cx| {
                        cx.emit(RefsEvent::OpenRepository(path.clone()));
                    })),
            );
        } else if !branch.is_head {
            items.push(
                MenuItem::new("refs.checkout", format!("Switch to {name}"))
                    .icon(LucideIcon::ArrowRightLeft)
                    .on_click(with(&this, {
                        let name = name.clone();
                        move |view, _, cx| view.checkout(Checkout::Branch(name.clone()), cx)
                    })),
            );
        }
        // Behind its upstream with nothing of its own: catch it up where
        // it is, without switching.
        if let Some(upstream) = branch.upstream.as_ref().filter(|u| {
            !branch.is_head && elsewhere.is_none() && !u.gone && u.ahead == 0 && u.behind > 0
        }) {
            let behind = upstream.behind;
            items.push(
                MenuItem::new(
                    "refs.fast-forward",
                    format!(
                        "Fast-Forward to {}",
                        upstream
                            .name
                            .strip_prefix("refs/heads/")
                            .unwrap_or(&upstream.name)
                    ),
                )
                .icon(LucideIcon::FastForward)
                .description(if behind == 1 {
                    "1 new commit, without switching".to_owned()
                } else {
                    format!("{behind} new commits, without switching")
                })
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| view.fast_forward(name.clone(), cx)
                })),
            );
        }
        if elsewhere.is_none() && !branch.is_head {
            items.push(
                MenuItem::new("refs.new-worktree", "Check Out in New Worktree…")
                    .icon(LucideIcon::FolderGit2)
                    .on_click(show(
                        &this,
                        RefDialog::AddWorktree {
                            branch: Some(name.clone()),
                        },
                    )),
            );
        }
        items.push(
            MenuItem::new("refs.new-branch", format!("New Branch from {name}…"))
                .icon(LucideIcon::GitBranchPlus)
                .on_click(show(
                    &this,
                    RefDialog::CreateBranch {
                        start: Some(name.clone()),
                    },
                )),
        );
        let integrate = self.integrate_items(&name, true, cx);
        if !integrate.is_empty() {
            items.push(MenuItem::separator());
            items.extend(integrate);
        }
        items.push(MenuItem::separator());
        items.extend(shown);

        // Remote branches with the same name first.
        let mut candidates: Vec<String> = snapshot
            .remote_branches
            .iter()
            .filter(|r| r.name != "HEAD")
            .map(|r| format!("{}/{}", r.remote, r.name))
            .collect();
        candidates.sort_by_key(|c| (!c.ends_with(&format!("/{name}")), c.clone()));
        candidates.truncate(30);
        if !candidates.is_empty() {
            let current = branch.upstream.as_ref().map(|u| u.name.clone());
            let upstreams: Vec<MenuItem> = candidates
                .into_iter()
                .enumerate()
                .map(|(i, upstream)| {
                    let selected = current.as_deref() == Some(upstream.as_str());
                    let label = if selected {
                        format!("{upstream} ✓")
                    } else {
                        upstream.clone()
                    };
                    MenuItem::new(SharedString::from(format!("refs.upstream.{i}")), label).on_click(
                        with(&this, {
                            let name = name.clone();
                            move |view, _, cx| {
                                let (name, upstream) = (name.clone(), upstream.clone());
                                view.run(
                                    format!("Track {upstream} from {name}"),
                                    move |repository| {
                                        repository.set_upstream(&name, Some(&upstream))
                                    },
                                    cx,
                                );
                            }
                        }),
                    )
                })
                .collect();
            items.push(
                MenuItem::submenu("refs.upstream", "Set Upstream", upstreams)
                    .icon(LucideIcon::Link),
            );
        }
        if branch.upstream.is_some() {
            items.push(
                MenuItem::new("refs.unset-upstream", "Stop Tracking Upstream")
                    .icon(LucideIcon::LinkBroken)
                    .on_click(with(&this, {
                        let name = name.clone();
                        move |view, _, cx| {
                            let name = name.clone();
                            view.run(
                                format!("Stop tracking upstream of {name}"),
                                move |repository| repository.set_upstream(&name, None),
                                cx,
                            );
                        }
                    })),
            );
        }
        if !snapshot.remotes.is_empty() {
            items.push(
                MenuItem::new("refs.request-pull", "Copy Pull Request Summary")
                    .icon(LucideIcon::Mail)
                    .on_click(with(&this, {
                        let name = name.clone();
                        move |_, _, cx| cx.emit(RefsEvent::RequestPull(name.clone()))
                    })),
            );
        }
        items.push(
            MenuItem::new("refs.new-tag", "New Tag Here…")
                .icon(LucideIcon::Tag)
                .on_click(show(
                    &this,
                    RefDialog::CreateTag {
                        target: Some(name.clone()),
                    },
                )),
        );
        items.push(Self::export_item(
            "refs.export",
            format!("refs/heads/{name}"),
            &name,
            cx,
        ));
        items.extend(crate::custom_commands::submenu(
            crate::custom_commands::CommandTarget::Branch,
            &crate::custom_commands::CommandSubject::Branch(name.clone()),
            &self.model.downgrade(),
            cx,
        ));
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("refs.rename", "Rename…")
                .icon(LucideIcon::Pencil)
                .on_click(show(&this, RefDialog::RenameBranch { name: name.clone() })),
        );
        items.push(
            MenuItem::new(
                "refs.describe",
                if snapshot.descriptions.contains_key(&name) {
                    "Edit Description…"
                } else {
                    "Add Description…"
                },
            )
            .icon(LucideIcon::NotebookPen)
            .on_click(show(
                &this,
                RefDialog::DescribeBranch { name: name.clone() },
            )),
        );
        items.push(copy_item(name.clone()));
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("refs.delete", "Delete…")
                .icon(LucideIcon::Trash)
                .disabled(branch.is_head || elsewhere.is_some())
                .on_click(show(
                    &this,
                    RefDialog::DeleteBranch {
                        name: name.clone(),
                        unmerged: false,
                    },
                )),
        );
        items
    }

    fn remote_menu(&self, remote: &str, branch: &str, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let full = format!("{remote}/{branch}");
        let target = self.remote_checkout(remote, branch);
        let integrate = self.integrate_items(&full, true, cx);
        let oid = self.snapshot(cx).and_then(|s| {
            s.remote_branches
                .iter()
                .find(|r| r.remote == remote && r.name == branch)
                .map(|r| r.oid.clone())
        });
        let mut items: Vec<MenuItem> = oid
            .map(|oid| Self::history_item(oid, cx))
            .into_iter()
            .collect();
        if branch != "HEAD" {
            items.push(Self::reflog_item(format!("refs/remotes/{full}"), cx));
            let review = full.clone();
            let weak = this.clone();
            items.push(
                MenuItem::new("refs.remote.since-last-look", "Review Since Last Look…")
                    .icon(LucideIcon::GitCompareArrows)
                    .description("What's new or rewritten since you last looked")
                    .on_click(move |_, _, cx| {
                        let this = weak.clone();
                        let _ = this.update(cx, |_, cx| {
                            cx.emit(RefsEvent::ReviewSinceLastLook(review.clone()));
                        });
                    }),
            );
        }
        if let Some(snapshot) = self.snapshot(cx) {
            items.push(self.hide_item(format!("refs/remotes/{full}"), snapshot));
        }
        items.extend([
            MenuItem::new(
                "refs.remote.checkout",
                format!("Switch to {}", target.label()),
            )
            .icon(LucideIcon::Check)
            .on_click(with(&this, move |view, _, cx| {
                view.checkout(target.clone(), cx);
            })),
            MenuItem::new("refs.remote.new-branch", format!("New Branch from {full}…"))
                .icon(LucideIcon::GitBranchPlus)
                .on_click(show(
                    &this,
                    RefDialog::CreateBranch {
                        start: Some(full.clone()),
                    },
                )),
            MenuItem::separator(),
            MenuItem::new(
                "refs.remote.delete",
                format!("Delete {branch} on {remote}…"),
            )
            .icon(LucideIcon::Trash)
            .on_click(show(
                &this,
                RefDialog::DeleteRemoteBranch {
                    remote: remote.to_owned(),
                    branch: branch.to_owned(),
                },
            )),
        ]);
        items.extend(integrate);
        items.push(MenuItem::separator());
        if let Some(web) = self
            .snapshot(cx)
            .and_then(|s| crate::web::remote_web(s, remote, cx))
        {
            let url = web.branch(branch);
            items.push(
                MenuItem::new("refs.remote.open-web", web.open_label())
                    .icon(LucideIcon::ExternalLink)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        items.push(copy_item(full));
        items
    }

    fn remote_header_menu(&self, remote: &str, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let name = remote.to_owned();
        let found = self
            .snapshot(cx)
            .and_then(|s| s.remotes.iter().find(|r| r.name == remote).cloned());
        let url = found
            .as_ref()
            .and_then(|r| r.fetch_url.clone())
            .unwrap_or_default();
        let more_push_urls = found.as_ref().map_or(0, |r| r.more_push_urls);
        // Copy Everything also brings the branches only another remote has:
        // origin's, or the first other remote's.
        let copy_from = self.snapshot(cx).and_then(|s| {
            let others: Vec<&str> = s
                .remotes
                .iter()
                .map(|r| r.name.as_str())
                .filter(|r| *r != remote)
                .collect();
            others
                .iter()
                .find(|r| **r == "origin")
                .or_else(|| others.first())
                .map(|r| (*r).to_owned())
        });
        // With two or more remotes, pushes can go to one (a fork) while
        // each branch still pulls from its upstream.
        let (several, is_push_default) = self.snapshot(cx).map_or((false, false), |s| {
            (
                s.remotes.len() > 1,
                s.push_default.as_deref() == Some(remote),
            )
        });
        let push_default = several.then(|| {
            let name = name.clone();
            MenuItem::new(
                "refs.remote.push-default",
                format!("Push to {name} by Default"),
            )
            .checked(is_push_default)
            .description(if is_push_default {
                "Pushes go here; pulls still come from each branch's upstream".to_owned()
            } else {
                "For a fork: pull from upstreams, push here".to_owned()
            })
            .icon(LucideIcon::Upload)
            .on_click(with(&this, move |view, _, cx| {
                let name = name.clone();
                let (label, remote) = if is_push_default {
                    (format!("Stop pushing to {name} by default"), None)
                } else {
                    (format!("Push to {name} by default"), Some(name))
                };
                view.run(
                    label,
                    move |repository| repository.set_push_default(remote.as_deref()),
                    cx,
                );
            }))
        });
        let push_url = found.and_then(|r| r.push_url);
        let copy_url_label = if push_url.is_some() {
            "Copy Fetch URL"
        } else {
            "Copy URL"
        };
        let copy_push_url = push_url.clone().map(|push_url| {
            MenuItem::new("refs.remote.copy-push-url", "Copy Push URL")
                .icon(LucideIcon::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(push_url.clone()));
                })
        });
        let mut items: Vec<MenuItem> = vec![
            MenuItem::new("refs.remote.fetch", format!("Fetch {name}"))
                .icon(LucideIcon::RefreshCw)
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| {
                        let name = name.clone();
                        view.model.update(cx, |model, cx| {
                            model.run_network(
                                format!("Fetch {name}"),
                                move |repository, progress, cancel| {
                                    repository.fetch(
                                        Some(&name),
                                        true,
                                        Some(progress),
                                        Some(cancel),
                                    )
                                },
                                cx,
                            );
                        });
                    }
                })),
            MenuItem::new("refs.remote.check-connection", "Check Connection…")
                .icon(LucideIcon::Globe)
                .description("Why fetch or push can't reach it")
                .on_click({
                    let this = this.clone();
                    let name = name.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, |_, cx| {
                            cx.emit(RefsEvent::CheckConnection(name.clone()));
                        });
                    }
                }),
            MenuItem::new("refs.remote.update-head", "Update Default Branch")
                .icon(LucideIcon::GitBranch)
                .description(format!("Ask {name} which branch is its default"))
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| {
                        let name = name.clone();
                        view.model.update(cx, |model, cx| {
                            model.run_network(
                                format!("Update {name}'s default branch"),
                                move |repository, _, cancel| {
                                    repository.update_remote_head(&name, Some(cancel)).map(drop)
                                },
                                cx,
                            );
                        });
                    }
                })),
            MenuItem::new("refs.remote.fetch-branches", "Choose Branches to Fetch…")
                .icon(LucideIcon::ListFilter)
                .description("Fetch only some branches, or all again")
                .on_click(show(
                    &this,
                    RefDialog::FetchBranches {
                        remote: name.clone(),
                    },
                )),
            MenuItem::new(
                "refs.remote.copy-all",
                format!("Copy Everything to {name}…"),
            )
            .icon(LucideIcon::CopyPlus)
            .description("Every branch and tag, as when moving to a new host")
            .on_click(show(
                &this,
                RefDialog::CopyToRemote {
                    target: name.clone(),
                    from: copy_from,
                },
            )),
            MenuItem::separator(),
            MenuItem::new(
                "refs.remote.get-stashes",
                format!("Get Stashes from {name}"),
            )
            .icon(LucideIcon::ArchiveArrowDown)
            .description("Ones you sent there from another computer")
            .on_click(with(&this, {
                let name = name.clone();
                move |view, _, cx| view.get_stashes(name.clone(), cx)
            })),
            MenuItem::new(
                "refs.remote.remove-stashes",
                format!("Remove Your Sent Stashes from {name}\u{2026}"),
            )
            .icon(LucideIcon::ArchiveX)
            .on_click(show(
                &this,
                RefDialog::RemoveSentStashes {
                    remote: name.clone(),
                },
            )),
            MenuItem::new("refs.remote.get-notes", format!("Get Notes from {name}"))
                .icon(LucideIcon::StickyNote)
                .description("Commit notes, merged into yours")
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| view.get_notes(name.clone(), cx)
                })),
            MenuItem::new("refs.remote.send-notes", format!("Send Notes to {name}"))
                .icon(LucideIcon::StickyNote)
                .description("Your commit notes, after getting theirs")
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| view.send_notes(name.clone(), cx)
                })),
            MenuItem::separator(),
            MenuItem::new("refs.remote.edit-url", "Edit URLs…")
                .icon(LucideIcon::Link)
                .on_click(show(
                    &this,
                    RefDialog::EditRemoteUrl {
                        name: name.clone(),
                        url: url.clone(),
                        push_url,
                        more_push_urls,
                    },
                )),
            MenuItem::new("refs.remote.rename", "Rename…")
                .icon(LucideIcon::Pencil)
                .on_click(show(&this, RefDialog::RenameRemote { name: name.clone() })),
            MenuItem::new("refs.remote.remove", "Remove…")
                .icon(LucideIcon::Trash)
                .on_click(show(&this, RefDialog::RemoveRemote { name: name.clone() })),
            MenuItem::separator(),
            MenuItem::new("refs.remote.copy-url", copy_url_label)
                .icon(LucideIcon::Copy)
                .disabled(url.is_empty())
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                }),
        ];
        items.extend(copy_push_url);
        if let Some(item) = push_default {
            // After Fetch, with the fetch and push settings.
            items.insert(2, item);
        }
        items
    }

    /// Switching to a remote branch checks out a local branch of the same
    /// name when one exists, and otherwise creates a tracking branch.
    fn remote_checkout(&self, remote: &str, branch: &str) -> Checkout {
        if self.lookups.local_branches.contains(branch) {
            Checkout::Branch(branch.to_owned())
        } else {
            Checkout::Remote {
                remote: remote.to_owned(),
                branch: branch.to_owned(),
                local: branch.to_owned(),
            }
        }
    }

    fn tag_menu(&self, tag: &str, snapshot: &Snapshot, cx: &Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let name = tag.to_owned();
        let target = snapshot
            .tags
            .iter()
            .find(|t| t.name == name)
            .map(|t| t.target.clone());
        let mut items: Vec<MenuItem> = target
            .map(|oid| Self::history_item(oid, cx))
            .into_iter()
            .collect();
        items.push(self.hide_item(format!("refs/tags/{name}"), snapshot));
        if snapshot.tags.iter().any(|t| t.name == name && t.annotated) {
            items.push(
                MenuItem::new("refs.tag.check", "Check Tag…")
                    .description("Who made it, its message, and its signature")
                    .icon(LucideIcon::ShieldCheck)
                    .on_click(show(&this, RefDialog::CheckTag { name: name.clone() })),
            );
        }
        items.extend([
            MenuItem::new("refs.tag.checkout", "Switch to Tag (Detached)")
                .icon(LucideIcon::Check)
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| view.checkout(Checkout::Detached(name.clone()), cx)
                })),
            MenuItem::new("refs.tag.new-branch", format!("New Branch from {name}…"))
                .icon(LucideIcon::GitBranchPlus)
                .on_click(show(
                    &this,
                    RefDialog::CreateBranch {
                        start: Some(name.clone()),
                    },
                )),
        ]);
        for (i, remote) in snapshot.remotes.iter().enumerate() {
            let remote = remote.name.clone();
            items.push(
                MenuItem::new(
                    SharedString::from(format!("refs.tag.push.{i}")),
                    format!("Push to {remote}"),
                )
                .icon(LucideIcon::Upload)
                .on_click(with(&this, {
                    let name = name.clone();
                    move |view, _, cx| {
                        let (name, remote) = (name.clone(), remote.clone());
                        view.model.update(cx, |model, cx| {
                            model.run_network(
                                format!("Push tag {name} to {remote}"),
                                move |repository, _, _| repository.push_tag(&remote, &name),
                                cx,
                            );
                        });
                    }
                })),
            );
        }
        for (i, remote) in snapshot.remotes.iter().enumerate() {
            items.push(
                MenuItem::new(
                    SharedString::from(format!("refs.tag.replace.{i}")),
                    format!("Replace on {}…", remote.name),
                )
                .description("After moving it: push over the tag there")
                .icon(LucideIcon::CloudUpload)
                .on_click(show(
                    &this,
                    RefDialog::ReplaceRemoteTag {
                        remote: remote.name.clone(),
                        name: name.clone(),
                    },
                )),
            );
        }
        for (i, remote) in snapshot.remotes.iter().enumerate() {
            items.push(
                MenuItem::new(
                    SharedString::from(format!("refs.tag.sync.{i}")),
                    format!("Sync All Tags with {}…", remote.name),
                )
                .icon(LucideIcon::ArrowDownUp)
                .on_click(show(
                    &this,
                    RefDialog::SyncTags {
                        remote: remote.name.clone(),
                    },
                )),
            );
        }
        if !snapshot.remotes.is_empty() {
            items.push(
                MenuItem::new("refs.tag.release", "Create Release…")
                    .icon(LucideIcon::Rocket)
                    .on_click(with(&this, {
                        let name = name.clone();
                        move |_, _, cx| cx.emit(RefsEvent::CreateRelease(name.clone()))
                    })),
            );
        }
        items.push(Self::export_item(
            "refs.tag.export",
            format!("refs/tags/{name}"),
            &name,
            cx,
        ));
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("refs.tag.delete", "Delete…")
                .icon(LucideIcon::Trash)
                .on_click(show(&this, RefDialog::DeleteTag { name: name.clone() })),
        );
        for (i, remote) in snapshot.remotes.iter().enumerate() {
            items.push(
                MenuItem::new(
                    SharedString::from(format!("refs.tag.delete-remote.{i}")),
                    format!("Delete on {}…", remote.name),
                )
                .icon(LucideIcon::CloudOff)
                .on_click(show(
                    &this,
                    RefDialog::DeleteRemoteTag {
                        remote: remote.name.clone(),
                        name: name.clone(),
                    },
                )),
            );
        }
        items.extend(self.integrate_items(&name, false, cx));
        items.push(MenuItem::separator());
        items.push(copy_item(name));
        items
    }

    /// A row's menu, built from the snapshot as it is when the menu opens
    /// so rows needn't keep a copy of it; empty if the ref has gone.
    fn ref_menu(
        &self,
        cx: &Context<Self>,
        build: impl FnOnce(&Self, &Snapshot, &Context<Self>) -> Option<Vec<MenuItem>>,
    ) -> Vec<MenuItem> {
        self.snapshot(cx)
            .and_then(|snapshot| build(self, snapshot, cx))
            .unwrap_or_default()
    }

    fn set_menu(&self, items: Vec<MenuItem>, cx: &mut Context<Self>) {
        self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Shows the menu `build` makes for `revision` (`spec` names it
    /// unambiguously for Git), with what merging it into the current
    /// branch would meet filling in beside Merge as it's worked out.
    fn set_ref_menu(
        &mut self,
        revision: String,
        spec: String,
        build: impl FnOnce(&mut Self, &mut Context<Self>) -> Vec<MenuItem>,
        cx: &mut Context<Self>,
    ) {
        self.load_merge_preview(revision, spec, cx);
        let items = build(self, cx);
        self.set_menu(items, cx);
    }

    /// Works out, with `git merge-tree`, whether merging `spec` into the
    /// current branch would conflict, kept under `revision`. Skipped
    /// while another operation is under way, or on a detached HEAD.
    fn load_merge_preview(&mut self, revision: String, spec: String, cx: &mut Context<Self>) {
        self.merge_preview_generation += 1;
        let generation = self.merge_preview_generation;
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let Head::Branch {
            name: current,
            oid: Some(_),
        } = &snapshot.head
        else {
            self.merge_preview = None;
            return;
        };
        if snapshot.operation.is_some() || *current == revision {
            self.merge_preview = None;
            return;
        }
        let dirty = !snapshot.changes.is_empty();
        let cancel = bonsai_git::CancelToken::new();
        let rebase_cancel = cancel.clone();
        let asked = revision.clone();
        let rebase_asked = revision.clone();
        self.merge_preview = Some(MergePreviewState {
            revision,
            generation,
            dirty,
            result: None,
            rebase: None,
            cancel,
            keeps_merges: false,
            reapply_copies: None,
        });
        let repository = self.model.read(cx).repository().clone();
        let rebase_repository = repository.clone();
        let rebase_spec = spec.clone();
        let rebase_task = cx.background_spawn(async move {
            // Rebase from the menu keeps the branch's merges when it has
            // some worth keeping, which the preview can't replay: its
            // badge then shows whether merging would conflict. Unsure
            // counts as keeping them.
            let keeps_merges = rebase_repository
                .branch_merges(&rebase_spec)
                .map_or(true, bonsai_git::BranchMerges::keep_by_default);
            let preview = rebase_repository
                .rebase_preview(&rebase_spec, Some(&rebase_cancel))
                .map_err(|error| error.to_string());
            (keeps_merges, preview)
        });
        cx.spawn(async move |this, cx| {
            let (keeps_merges, result) = rebase_task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(preview) = this
                    .merge_preview
                    .as_mut()
                    .filter(|p| p.generation == generation && p.revision == rebase_asked)
                else {
                    return;
                };
                preview.keeps_merges = keeps_merges;
                preview.rebase = Some(result);
                this.menu.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        })
        .detach();
        let task = cx.background_spawn(async move {
            repository
                .merge_preview("HEAD", &spec)
                .map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(preview) = this
                    .merge_preview
                    .as_mut()
                    .filter(|p| p.generation == generation && p.revision == asked)
                else {
                    return;
                };
                preview.result = Some(result);
                // The menu's badges read the result as they draw.
                this.menu.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        })
        .detach();
    }

    /// The Integrate dialog's line on what bringing the revision in would
    /// meet, and whether it warns of conflicts.
    fn integrate_note(&self, open: &RefDialog) -> Option<(String, bool)> {
        let RefDialog::Integrate { revision } = open else {
            return None;
        };
        let mode = self.integrate_mode;
        // No preview knows a rebase that leaves old copies out.
        if mode == IntegrateMode::Rebase
            && self.leave_out_rewritten
            && self.rewrite_for(revision).is_some()
        {
            return None;
        }
        // Keeping merges replays them too, which the preview leaves out.
        if mode == IntegrateMode::Rebase
            && self.keep_merges_for(revision) != Some(true)
            && let Some(outlook) = self.rebase_outlook(revision)
        {
            let note = match outlook {
                RebaseOutlook::Checking => {
                    Some(("Checking each commit for conflicts…".to_owned(), false))
                }
                RebaseOutlook::Ready(preview) => rebase_note(
                    preview,
                    revision,
                    self.reapply_copies_for(revision).unwrap_or(false),
                ),
            };
            if note.is_some() {
                return note;
            }
        }
        let outlook = self.merge_outlook(revision)?;
        if mode != IntegrateMode::Rebase {
            let options = self.merge_options;
            match (&outlook, options.prefer) {
                (MergeOutlook::Conflicts(files), Some(side)) => {
                    // -X settles clashing edits, not a file deleted or
                    // renamed on one side and changed on the other.
                    let who = match side {
                        bonsai_git::Side::Ours => "yours",
                        bonsai_git::Side::Theirs => "theirs",
                    };
                    return Some((
                        format!(
                            "Conflicts in {}: clashing edits take {who}, though a deleted or renamed file can still stop the merge",
                            file_list(files)
                        ),
                        true,
                    ));
                }
                (MergeOutlook::FastForward, _)
                    if options.no_commit && mode == IntegrateMode::Merge =>
                {
                    return Some((
                        "Merges without conflicts, stopping before the merge commit".to_owned(),
                        false,
                    ));
                }
                (MergeOutlook::Conflicts(files), None) if options.ignore_space => {
                    return Some((
                        format!(
                            "Conflicts in {}, unless they're only in spacing",
                            file_list(files)
                        ),
                        true,
                    ));
                }
                _ => {}
            }
        }
        outlook.note(mode)
    }

    /// What replaying the current branch onto `revision` commit by commit
    /// would meet: `None` when it wasn't asked or Git can't tell, such as
    /// before 2.40.
    fn rebase_outlook(&self, revision: &str) -> Option<RebaseOutlook<'_>> {
        let preview = self
            .merge_preview
            .as_ref()
            .filter(|p| p.revision == revision)?;
        match &preview.rebase {
            None => Some(RebaseOutlook::Checking),
            Some(Ok(found)) => Some(RebaseOutlook::Ready(found)),
            Some(Err(_)) => None,
        }
    }

    /// What the merge preview says about `revision`: `None` when it wasn't
    /// asked, or Git can't tell (such as before 2.38, or for unrelated
    /// histories).
    fn merge_outlook(&self, revision: &str) -> Option<MergeOutlook> {
        let preview = self
            .merge_preview
            .as_ref()
            .filter(|p| p.revision == revision)?;
        match &preview.result {
            None => Some(MergeOutlook::Checking),
            Some(Ok(found)) => Some(MergeOutlook::from_preview(found, preview.dirty)),
            Some(Err(_)) => None,
        }
    }

    /// For a rebase in the Integrate dialog onto a revision whose merges
    /// have been counted, and when the branch merged other work in: the
    /// hint under "Keep merge commits", and whether it's checked.
    fn keep_merges_choice(&self, open: &RefDialog, current: &str) -> Option<(String, bool)> {
        let RefDialog::Integrate { revision } = open else {
            return None;
        };
        if self.integrate_mode != IntegrateMode::Rebase {
            return None;
        }
        let (_, merges) = self
            .branch_merges
            .as_ref()
            .filter(|(counted, _)| counted == revision)?;
        if merges.branches == 0 {
            return None;
        }
        let count = |n: usize| {
            if n == 1 {
                "1 merge".to_owned()
            } else {
                format!("{n} merges")
            }
        };
        let hint = if !self.keep_merges {
            format!(
                "{current} has {} of other work. Unchecked, their commits are lined up one after another instead.",
                count(merges.branches)
            )
        } else if merges.catching_up > 0 || !merges.from_fork_point {
            format!(
                "{current} merged in work that's newer than where it started, so keeping merges leaves its own commits on their old base. Uncheck to line everything up on {revision}."
            )
        } else {
            "Merged branches are merged again on top. A merge that needed conflicts resolved needs them resolved again."
                .to_owned()
        };
        Some((hint, self.keep_merges))
    }

    /// The Integrate dialog's options for a merge or squash merge: how to
    /// settle lines both sides changed, whitespace, and stopping before
    /// the commit. Folded away under one line until asked for.
    fn render_merge_options(
        &self,
        open: &RefDialog,
        current: &str,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let RefDialog::Integrate { revision } = open else {
            return None;
        };
        if self.integrate_mode == IntegrateMode::Rebase {
            return None;
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let options = self.merge_options;
        let merging = self.integrate_mode == IntegrateMode::Merge;
        let summary = merge_options_summary(options, merging);
        let toggle = div()
            .id("refs.dialog.merge-options")
            .flex()
            .items_center()
            .gap(px(4.))
            .text_sm()
            .text_color(c.muted_foreground)
            .cursor_pointer()
            .child(
                lucide(if self.merge_options_open {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(px(14.))
                .text_color(c.muted_foreground),
            )
            .child("Options")
            .when(!self.merge_options_open && !summary.is_empty(), |this| {
                this.child(div().text_color(c.foreground).child(format!("· {summary}")))
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.merge_options_open = !this.merge_options_open;
                cx.notify();
            }));
        if !self.merge_options_open {
            return Some(toggle.into_any_element());
        }
        let sides: [(Option<bonsai_git::Side>, &str); 3] = [
            (None, "Stop to Resolve"),
            (Some(bonsai_git::Side::Ours), "Keep Mine"),
            (Some(bonsai_git::Side::Theirs), "Take Theirs"),
        ];
        let selected = sides
            .iter()
            .position(|(side, _)| *side == options.prefer)
            .map(|i| SharedString::from(i.to_string()));
        let mut group = ToggleGroup::new("refs.dialog.merge-prefer")
            .aria_label("Lines both branches changed")
            .segmented(true)
            .value(selected);
        for (i, (_, label)) in sides.iter().enumerate() {
            group = group.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("refs.dialog.merge-prefer.{i}")),
                    i.to_string(),
                )
                .aria_label(*label)
                .child(div().text_xs().child(*label)),
            );
        }
        let view = cx.entity().downgrade();
        let group = group.on_change(move |next, _, cx| {
            if let Some((side, _)) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| sides.get(i))
            {
                let side = *side;
                let _ = view.update(cx, |view, cx| {
                    view.merge_options.prefer = side;
                    cx.notify();
                });
            }
        });
        let prefer_hint = match options.prefer {
            None => {
                "Where both branches changed the same lines, the merge stops so you can choose."
                    .to_owned()
            }
            Some(bonsai_git::Side::Ours) => format!(
                "Where both changed the same lines, {current}'s lines win. Everything else from {revision} still comes in."
            ),
            Some(bonsai_git::Side::Theirs) => format!(
                "Where both changed the same lines, {revision}'s lines win. Everything else on {current} stays."
            ),
        };
        let hint = |text: String| div().text_xs().text_color(c.muted_foreground).child(text);
        let check = |id: &'static str,
                     label: &'static str,
                     checked: bool,
                     set: fn(&mut bonsai_git::MergeOptions, bool),
                     cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_sm()
                .child(
                    Checkbox::new(id)
                        .checked(checked)
                        .aria_label(label)
                        .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                            set(&mut this.merge_options, *checked);
                            cx.notify();
                        })),
                )
                .child(label)
        };
        let panel = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pl(px(18.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_sm()
                            .child("Lines both branches changed"),
                    )
                    .child(div().flex().child(group))
                    .child(hint(prefer_hint)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(check(
                        "refs.dialog.merge-ignore-space",
                        "Ignore whitespace changes",
                        options.ignore_space,
                        |o, on| o.ignore_space = on,
                        cx,
                    ))
                    .child(hint(
                        format!("Lines that differ only in spaces or tabs count as unchanged, so reindenting doesn't conflict. {revision}'s spacing-only changes are left out."),
                    )),
            )
            .when(merging, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(check(
                            "refs.dialog.merge-no-commit",
                            "Stop before committing",
                            options.no_commit,
                            |o, on| o.no_commit = on,
                            cx,
                        ))
                        .child(hint(
                            "The merge waits in Changes, staged, for you to look over and commit."
                                .to_owned(),
                        )),
                )
            });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(toggle)
                .child(panel)
                .into_any_element(),
        )
    }

    /// New Branch's choice of history: the start's, or none.
    fn render_new_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let key = match self.new_history {
            NewHistory::Continue => "continue",
            NewHistory::Empty => "empty",
            NewHistory::KeepFiles => "files",
        };
        let view = cx.entity().downgrade();
        ToggleGroup::new("refs.new_history")
            .aria_label("History")
            .segmented(true)
            .value([key])
            .item(
                ToggleGroupItem::new("refs.new_history.continue", "continue").child("With History"),
            )
            .item(ToggleGroupItem::new("refs.new_history.empty", "empty").child("Empty"))
            .item(ToggleGroupItem::new("refs.new_history.files", "files").child("Files Only"))
            .on_change(move |values, _, cx| {
                let history = match values.first().map(SharedString::as_ref) {
                    Some("empty") => NewHistory::Empty,
                    Some("files") => NewHistory::KeepFiles,
                    _ => NewHistory::Continue,
                };
                let _ = view.update(cx, |view, cx| {
                    view.new_history = history;
                    cx.notify();
                });
            })
    }

    /// The Subtrees dialog's body: what to do, the subtrees here, and the
    /// fields.
    fn render_subtrees(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        use bonsai_git::SubtreeAction as A;
        let c = &theme.colors;
        let key = |action| match action {
            A::Add => "add",
            A::Pull => "pull",
            A::Push => "push",
        };
        let view = cx.entity().downgrade();
        let actions = ToggleGroup::new("refs.subtree.action")
            .aria_label("What to do")
            .segmented(true)
            .value([key(self.subtree.action)])
            .item(ToggleGroupItem::new("refs.subtree.add", "add").child("Add"))
            .item(ToggleGroupItem::new("refs.subtree.pull", "pull").child("Pull"))
            .item(ToggleGroupItem::new("refs.subtree.push", "push").child("Push"))
            .on_change(move |values, _, cx| {
                let action = match values.first().map(SharedString::as_ref) {
                    Some("pull") => A::Pull,
                    Some("push") => A::Push,
                    _ => A::Add,
                };
                let _ = view.update(cx, |view, cx| view.set_subtree_action(action, cx));
            });
        let found: Vec<bonsai_git::Subtree> = match &self.subtrees {
            Some(Ok(found)) => found.clone(),
            _ => Vec::new(),
        };
        let rows = found.into_iter().enumerate().map(|(i, subtree)| {
            let from = match (&subtree.repository, &subtree.branch) {
                (Some(repository), Some(branch)) => format!("{repository} · {branch}"),
                (Some(repository), None) => repository.clone(),
                _ => "Added outside Bonsai: name its repository below".to_owned(),
            };
            div()
                .id(SharedString::from(format!("refs.subtree.found.{i}")))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(c.muted))
                .child(
                    lucide(LucideIcon::FolderGit2)
                        .size(px(14.))
                        .flex_none()
                        .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .font_family(theme.fonts.mono.clone())
                        .child(subtree.prefix.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(from),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_subtree(&subtree, window, cx);
                }))
        });
        let inputs = self.inputs.as_ref().map(|i| {
            (
                i.subtree_repository.clone(),
                i.subtree_branch.clone(),
                i.subtree_folder.clone(),
            )
        });
        let (repository, _, folder) = self.subtree_fields(cx);
        let typed_folder = self
            .inputs
            .as_ref()
            .is_some_and(|i| !i.subtree_folder.read(cx).value().trim().is_empty());
        let hint = (self.subtree.action == A::Add && !typed_folder && !repository.is_empty())
            .then(|| format!("Goes in {folder}"));
        let problem = self.subtree_problem(cx).filter(|p| !p.is_empty());
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().child(actions))
            .when(
                matches!(&self.subtrees, Some(Ok(found)) if !found.is_empty()),
                |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child("Subtrees here"),
                            )
                            .child(
                                div()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(c.border)
                                    .p(px(2.))
                                    .children(rows),
                            ),
                    )
                },
            )
            .when_some(inputs, |this, (repository, branch, folder)| {
                this.child(Input::new(&repository).aria_label("Repository"))
                    .child(Input::new(&branch).aria_label("Branch"))
                    .child(Input::new(&folder).aria_label("Folder"))
            })
            .when_some(hint, |this, hint| {
                this.child(div().text_xs().text_color(c.muted_foreground).child(hint))
            })
            .when(self.subtree.action != A::Push, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_sm()
                        .child(
                            Checkbox::new("refs.subtree.squash")
                                .checked(self.subtree.squash)
                                .aria_label("Squash its history into one commit")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.subtree.squash = *checked;
                                    cx.notify();
                                })),
                        )
                        .child("Squash its history into one commit"),
                )
            })
            .when_some(problem, |this, problem| {
                this.child(div().text_xs().text_color(c.destructive).child(problem))
            })
    }

    fn render_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let Some(open) = self.dialog.clone() else {
            return dialog(
                "refs.dialog",
                &self.handle,
                dialog_popup("refs.dialog.popup", "Branch", cx),
                window,
                cx,
            );
        };
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let current = self.snapshot(cx).map_or_default(|s| match &s.head {
            Head::Branch { name, .. } => name.clone(),
            Head::Detached { oid } => oid.short().to_owned(),
        });
        let (title, description, confirm, destructive) = match &open {
            RefDialog::CreateBranch { start } => {
                let start = start.as_deref().unwrap_or(&current);
                (
                    "New Branch".to_owned(),
                    match self.new_history {
                        NewHistory::Continue => format!("Starts at {start}."),
                        NewHistory::Empty => "Starts with no commits and no tracked files, for something like a docs or gh-pages branch. You switch to it, and untracked files stay; commit or stash changes first. The branch exists once you commit.".to_owned(),
                        NewHistory::KeepFiles => format!("Starts with no commits, with {start}'s files staged for a first commit that has none of the history before it. You switch to it, and uncommitted changes stay as they are. The branch exists once you commit."),
                    },
                    "Create Branch",
                    false,
                )
            }
            RefDialog::PullFromHere { start, .. } => {
                let short: String = start.chars().take(7).collect();
                (
                    "Open Pull Request from Here".to_owned(),
                    format!(
                        "A new branch starts at {short}. It's pushed, then New Pull Request opens for it. You stay on {current}."
                    ),
                    "Create and Push",
                    false,
                )
            }
            RefDialog::StashBranch { message, .. } => (
                "New Branch from Stash".to_owned(),
                format!(
                    "“{message}” goes back onto the commit it was stashed from, on a new branch, so it applies cleanly. The stash is then dropped."
                ),
                "Create Branch",
                false,
            ),
            RefDialog::RewordLater { message, .. } => (
                "Reword Later".to_owned(),
                format!(
                    "Commits a new message for \u{201c}{}\u{201d} on its own, leaving what's staged alone. Edit Commits gives it to that commit the next time you tidy the branch.",
                    message.lines().next().unwrap_or_default()
                ),
                "Commit Message",
                false,
            ),
            RefDialog::DescribeBranch { name } => (
                format!("Describe {name}"),
                "What the branch is for. It shows when you point at the branch, and starts the description of its pull request."
                    .to_owned(),
                "Save",
                false,
            ),
            RefDialog::RenameBranch { name } => (
                format!("Rename {name}"),
                "The upstream and settings move with the branch.".to_owned(),
                "Rename",
                false,
            ),
            RefDialog::DeleteBranch {
                name,
                unmerged: false,
            } => (
                format!("Delete {name}?"),
                "The branch's commits stay reachable from other branches that contain them."
                    .to_owned(),
                "Delete",
                true,
            ),
            RefDialog::DeleteBranch {
                name,
                unmerged: true,
            } => (
                format!("{name} is not merged"),
                "Its commits are not on its upstream or on HEAD. Deleting it anyway can lose them, though they stay in the reflog for a while."
                    .to_owned(),
                "Delete Anyway",
                true,
            ),
            RefDialog::CreateTag { target } => (
                "New Tag".to_owned(),
                format!("Tags {}.", target.as_deref().unwrap_or(&current)),
                "Create Tag",
                false,
            ),
            RefDialog::DeleteTag { name } => (
                format!("Delete tag {name}?"),
                "This deletes the local tag only. Remote copies stay.".to_owned(),
                "Delete",
                true,
            ),
            RefDialog::ResetHard { target } => (
                format!("Reset {current} to {target}?"),
                "Every uncommitted change is discarded and commits after it leave the branch. You can undo this with ⌘Z."
                    .to_owned(),
                "Reset and Discard",
                true,
            ),
            RefDialog::AddRemote => (
                "Add Remote".to_owned(),
                "Any URL Git understands works: HTTPS, SSH, or a path to another repository."
                    .to_owned(),
                "Add Remote",
                false,
            ),
            RefDialog::EditRemoteUrl {
                name,
                more_push_urls,
                ..
            } => (
                format!("Edit {name} URLs"),
                match more_push_urls {
                    0 => "Pushes can go to a URL of their own, such as SSH for a repository \
                          you fetch over HTTPS."
                        .to_owned(),
                    more => format!(
                        "Pushes also go to {more} more {}, not shown here. Changing the push \
                         URL replaces {}.",
                        if *more == 1 { "URL" } else { "URLs" },
                        if *more == 1 { "it" } else { "them" },
                    ),
                },
                "Save",
                false,
            ),
            RefDialog::MovePath { from } => (
                format!(
                    "Move {}",
                    from.file_name().unwrap_or_default().to_string_lossy()
                ),
                "Type its new path in the repository. Git stages the move as a rename, so history follows it. Changing only the case works too, even on a disk that ignores case.".to_owned(),
                "Move",
                false,
            ),
            RefDialog::RenameRemote { name } => (
                format!("Rename {name}"),
                "Remote branches and upstreams follow the new name.".to_owned(),
                "Rename",
                false,
            ),
            RefDialog::SendStash {
                remote, message, ..
            } => (
                format!("Send this stash to {remote}?"),
                format!(
                    "\u{201c}{}\u{201d} goes to {remote}, with any commits under it that {remote} doesn't have yet, for your other computers to get with Get Stashes. Anyone who can read {remote} can see it, untracked files included, and a host may keep it after you remove it.",
                    stash_title(message).0
                ),
                "Send",
                false,
            ),
            RefDialog::RemoveSentStashes { remote } => (
                format!("Remove your sent stashes from {remote}?"),
                "The stashes sent there under your email for Git are deleted from it. Each computer keeps the ones in its stash list, and stashes under other emails stay."
                    .to_owned(),
                "Remove",
                true,
            ),
            RefDialog::RemoveRemote { name } => (
                format!("Remove {name}?"),
                "Its remote branches disappear from Bonsai and branches stop tracking them. Nothing on the server changes."
                    .to_owned(),
                "Remove",
                true,
            ),
            RefDialog::ReplaceRemoteTag { remote, name } => (
                format!("Replace tag {name} on {remote}?"),
                match &self.remote_tag {
                    None => format!("Asking {remote} where its {name} points…"),
                    Some(Err(error)) => error.clone(),
                    Some(Ok(tag)) if tag.theirs.as_deref() == Some(tag.ours.as_str()) => {
                        format!("{remote}'s {name} already matches yours. Nothing to replace.")
                    }
                    Some(Ok(tag)) => match tag.theirs_commit.as_deref() {
                        None => format!("{remote} has no {name} yet, so this simply pushes yours."),
                        Some(commit) => format!(
                            "{remote}'s {name} points to {}. It moves to where yours points, unless someone changes it there first. Anyone who already fetched it keeps the old one until they fetch tags with force.",
                            &commit[..commit.len().min(7)]
                        ),
                    },
                },
                "Replace on Remote",
                true,
            ),
            RefDialog::DeleteRemoteTag { remote, name } => (
                format!("Delete tag {name} on {remote}?"),
                "This deletes the tag on the server for everyone. The local tag stays, so you can push it again.".to_owned(),
                "Delete on Remote",
                true,
            ),
            RefDialog::DeleteRemoteBranch { remote, branch } => (
                format!("Delete {branch} on {remote}?"),
                "This deletes the branch on the server for everyone. Local branches stay.".to_owned(),
                "Delete on Remote",
                true,
            ),
            RefDialog::CheckoutBlocked { target, blocker } => {
                let n = blocker.paths().len();
                let what = match blocker {
                    CheckoutBlocker::LocalChanges(_) => "changes to",
                    CheckoutBlocker::UntrackedFiles(_) => "untracked",
                };
                (
                    format!("Switch to {}?", target.label()),
                    format!(
                        "Switching would overwrite your {what} {n} file{}. Stash your changes first? You can apply the stash afterwards.",
                        if n == 1 { "" } else { "s" }
                    ),
                    "Stash and Switch",
                    false,
                )
            }
            RefDialog::StashChanges => (
                "Stash Changes".to_owned(),
                match self.stash_paths.as_slice() {
                    _ if self.only_staged_offered(cx) && self.stash_options.only_staged => "Puts your staged changes aside; unstaged changes and untracked files stay. Apply the stash to bring the staged changes back."
                        .to_owned(),
                    [] if self.stash_options.keep_staged => "Puts your uncommitted changes aside, then leaves the staged ones in place to try on their own. Apply the stash to bring the rest back."
                        .to_owned(),
                    [] => "Puts your uncommitted changes aside and cleans the working tree. Apply the stash to bring them back."
                        .to_owned(),
                    [path] => format!(
                        "Puts the changes to {} aside; everything else stays. Apply the stash to bring them back.",
                        path.display()
                    ),
                    paths => format!(
                        "Puts the changes to {} files aside; everything else stays. Apply the stash to bring them back.",
                        paths.len()
                    ),
                },
                "Stash",
                false,
            ),
            RefDialog::RenameStash { .. } => (
                "Rename Stash".to_owned(),
                "Git can't edit a stash's message in place, so the renamed stash moves to the top of the list. Its changes stay the same."
                    .to_owned(),
                "Rename",
                false,
            ),
            RefDialog::DropStash { message, .. } => (
                "Drop this stash?".to_owned(),
                format!("\u{201c}{message}\u{201d} is deleted. Its changes can't be applied afterwards."),
                "Drop",
                true,
            ),
            RefDialog::AddWorktree { .. } => (
                "New Worktree".to_owned(),
                "Checks a branch out in its own folder, so you can work on it without switching away from this one. It opens in a new tab."
                    .to_owned(),
                "Create Worktree",
                false,
            ),
            RefDialog::RemoveWorktree { path, dirty: false } => (
                format!("Remove {}?", path.file_name().unwrap_or_default().to_string_lossy()),
                format!(
                    "{} is deleted from disk. Its branch and commits stay in this repository.",
                    path.display()
                ),
                "Remove",
                true,
            ),
            RefDialog::AddSubmodule => (
                "Add Submodule".to_owned(),
                "Clones another repository into a folder of this one, pinned at its current commit. Commit the change to share it."
                    .to_owned(),
                "Add Submodule",
                false,
            ),
            RefDialog::SyncTags { remote } => (
                format!("Sync Tags with {remote}"),
                tag_sync_description(remote, self.loaded_tag_sync(remote)),
                "Sync",
                false,
            ),
            RefDialog::EditSubmodule { path, .. } => (
                format!("Edit Submodule {}", path.display()),
                "Changes .gitmodules, a change to commit so others get it too. This clone uses the new URL right away. Update to Latest from Remote follows the branch, or the remote's default one when it is empty."
                    .to_owned(),
                "Save",
                false,
            ),
            RefDialog::RemoveSubmodule { path } => (
                format!("Remove {}?", path.display()),
                "Its folder and its entry in .gitmodules are removed, staged for you to commit. The other repository is untouched."
                    .to_owned(),
                "Remove",
                true,
            ),
            RefDialog::FetchBranches { remote } => (
                format!("Branches to Fetch from {remote}"),
                match &self.fetch_scope {
                    None => format!("Asking {remote} for its branches…"),
                    Some(Err(error)) => error.clone(),
                    Some(Ok(scope)) => {
                        let mut text = format!(
                            "Right now, Fetch brings in {}. Leaving branches out keeps a big repository fast; they stay on {remote}.",
                            match scope.chosen.as_slice() {
                                _ if scope.all => "every branch".to_owned(),
                                [] => "no branches".to_owned(),
                                [one] => format!("only {one}"),
                                chosen => format!("{} of its branches", chosen.len()),
                            }
                        );
                        if !scope.listed_by_remote {
                            text.push(' ');
                            text.push_str(remote);
                            text.push_str(
                                " couldn't be reached, so only the branches you have copies of are listed.",
                            );
                        }
                        text
                    }
                },
                "Fetch These",
                false,
            ),
            RefDialog::CopyToRemote { target, from } => (
                format!("Copy Everything to {target}"),
                match &self.copy_plan {
                    None => "Listing what to copy…".to_owned(),
                    Some(Err(error)) => error.clone(),
                    Some(Ok(plan)) => copy_description(
                        target,
                        from.as_deref().filter(|_| self.copy_remote_only),
                        plan,
                    ),
                },
                "Copy Everything",
                false,
            ),
            RefDialog::JoinHistories { earlier, .. } => (
                format!(
                    "Join this history to {}?",
                    crate::purge_sheet::short_ref(earlier)
                ),
                match &self.join_plan {
                    None => "Working out what changes…".to_owned(),
                    Some(Err(error)) => error.clone(),
                    Some(Ok(plan)) => {
                        join_description(&crate::purge_sheet::short_ref(earlier), plan)
                    }
                },
                "Join Histories",
                true,
            ),
            RefDialog::CheckTag { name } => (
                format!("Tag {name}"),
                match &self.tag_check {
                    None => "Checking the tag's signature…".to_owned(),
                    Some(Err(error)) => error.clone(),
                    Some(Ok(check)) => check.signature.explanation.clone(),
                },
                "Show in History",
                false,
            ),
            RefDialog::Subtrees => match self.subtree.action {
                bonsai_git::SubtreeAction::Add => (
                    "Add Subtree".to_owned(),
                    "Brings another repository's files into a folder here, with its history merged in, as one commit. Unlike a submodule, everyone who clones gets the files."
                        .to_owned(),
                    "Add Subtree",
                    false,
                ),
                bonsai_git::SubtreeAction::Pull => (
                    "Pull Subtree".to_owned(),
                    "Merges what is new in the other repository's branch into the folder, as one commit."
                        .to_owned(),
                    "Pull",
                    false,
                ),
                bonsai_git::SubtreeAction::Push => (
                    "Push Subtree".to_owned(),
                    "Sends the commits here that changed the folder to a branch of the other repository, as commits of their own. Pushing to a new branch keeps theirs untouched."
                        .to_owned(),
                    "Push",
                    false,
                ),
            },
            RefDialog::MergeSeveral { .. } => (
                format!("Merge Branches into {current}"),
                "Every branch you choose comes in through one merge commit, with each as a parent. If they conflict, nothing changes, and you can merge them one at a time instead."
                    .to_owned(),
                match self.merge_chosen.len() {
                    0 | 1 => "Merge",
                    2 => "Merge 2 Branches",
                    3 => "Merge 3 Branches",
                    _ => "Merge Branches",
                },
                false,
            ),
            RefDialog::Integrate { revision } => match self.integrate_mode {
                IntegrateMode::Merge => (
                    format!("Merge {revision} into {current}?"),
                    format!("{current} gets {revision}'s commits, joined by a merge commit."),
                    "Merge",
                    false,
                ),
                IntegrateMode::SquashMerge => (
                    format!("Squash merge {revision} into {current}?"),
                    format!(
                        "Everything {revision} changes is staged on {current} as one change, ready to commit."
                    ),
                    "Squash Merge",
                    false,
                ),
                IntegrateMode::Rebase => (
                    format!("Rebase {current} onto {revision}?"),
                    format!(
                        "{current}'s own commits are replayed on top of {revision}, as new commits. You can undo this with ⌘Z."
                    ),
                    "Rebase",
                    false,
                ),
            },
            RefDialog::RemoveWorktree { path, dirty: true } => (
                format!("{} has changes", path.file_name().unwrap_or_default().to_string_lossy()),
                "It has uncommitted changes, skipped or set aside ones included, or untracked files. Removing it anyway deletes them for good."
                    .to_owned(),
                "Remove Anyway",
                true,
            ),
        };
        let with_name = open.has_name();
        let with_url = matches!(
            open,
            RefDialog::AddRemote
                | RefDialog::EditRemoteUrl { .. }
                | RefDialog::AddSubmodule
                | RefDialog::EditSubmodule { .. }
        );
        let name_value = self.name_value(cx);
        let moving = matches!(open, RefDialog::MovePath { .. });
        let invalid =
            with_name && !moving && !name_value.is_empty() && !is_valid_ref_name(&name_value);
        let taken =
            matches!(open, RefDialog::PullFromHere { .. }) && self.branch_taken(&name_value);
        let can_confirm = self.can_confirm(cx);
        let inputs = self
            .inputs
            .as_ref()
            .map(|i| (i.name.clone(), i.message.clone()));
        let url_input = self
            .inputs
            .as_ref()
            .map(|i| i.url.clone())
            .filter(|_| with_url);
        let editing_urls = matches!(open, RefDialog::EditRemoteUrl { .. });
        let editing_submodule = matches!(open, RefDialog::EditSubmodule { .. });
        let submodule_branch_input = self
            .inputs
            .as_ref()
            .map(|i| i.subtree_branch.clone())
            .filter(|_| editing_submodule);
        let push_url_input = self
            .inputs
            .as_ref()
            .map(|i| i.push_url.clone())
            .filter(|_| editing_urls);
        let stashing = matches!(open, RefDialog::StashChanges);
        let offer_only_staged = stashing && self.only_staged_offered(cx);
        let only_staged = offer_only_staged && self.stash_options.only_staged;
        let stash_input = self
            .inputs
            .as_ref()
            .map(|i| i.stash_message.clone())
            .filter(|_| {
                matches!(
                    open,
                    RefDialog::StashChanges | RefDialog::RenameStash { .. }
                )
            });
        let submodule = matches!(open, RefDialog::AddSubmodule).then(|| {
            (
                self.inputs.as_ref().map(|i| i.folder.clone()),
                Some(self.submodule_path(cx).display().to_string())
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "Goes in a folder named after the repository".to_owned()),
                self.submodule_problem(cx).filter(|p| !p.is_empty()),
            )
        });
        let worktree = matches!(open, RefDialog::AddWorktree { .. }).then(|| {
            let snapshot = self.snapshot(cx);
            let hint = if name_value.is_empty() {
                "Type a branch to check out, or a new name to create a branch from the current commit."
                    .to_owned()
            } else if snapshot.is_some_and(|s| s.branches.iter().any(|b| b.name == name_value)) {
                format!("Checks out the existing branch {name_value}.")
            } else {
                format!("Creates the branch {name_value} at {current}.")
            };
            (
                self.inputs.as_ref().map(|i| i.folder.clone()),
                hint,
                self.worktree_folder(cx).display().to_string(),
                self.worktree_problem(cx).filter(|p| !p.is_empty()),
            )
        });
        let paths: Vec<String> = match &open {
            RefDialog::CheckoutBlocked { blocker, .. } => blocker
                .paths()
                .iter()
                .take(8)
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            _ => Vec::new(),
        };
        let popup = dialog_popup("refs.dialog.popup", title.clone(), cx)
            .child(dialog_title("refs.dialog.title", cx).child(title))
            .child(dialog_description("refs.dialog.description", cx).child(description))
            .when_some(inputs.filter(|_| with_name), |this, (name, message)| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(Input::new(&name).aria_label(if moving {
                            "New path"
                        } else {
                            "Name"
                        }))
                        .when(invalid, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(c.destructive)
                                    .child("Names can't contain spaces, `..`, or ~ ^ : ? * [ \\."),
                            )
                        })
                        .when_some(
                            self.move_problem(cx).filter(|p| !p.is_empty()),
                            |this, problem| {
                                this.child(div().text_xs().text_color(c.destructive).child(problem))
                            },
                        )
                        .when(taken, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(c.destructive)
                                    .child("A branch with this name already exists."),
                            )
                        })
                        .when(matches!(open, RefDialog::CreateTag { .. }), |this| {
                            this.child(Textarea::new(&message).aria_label("Tag message"))
                        })
                        // Only from HEAD: a history-less branch takes HEAD's
                        // files, so another start would be ignored.
                        .when(
                            matches!(open, RefDialog::CreateBranch { start: None }),
                            |this| this.child(self.render_new_history(cx)),
                        )
                        .when(
                            matches!(open, RefDialog::CreateBranch { .. })
                                && self.new_history == NewHistory::Continue,
                            |this| {
                                this.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .text_sm()
                                        .child(
                                            Checkbox::new("refs.dialog.checkout")
                                                .checked(self.checkout_new)
                                                .aria_label("Switch to the new branch")
                                                .on_change(cx.listener(
                                                    |this, checked: &bool, _, cx| {
                                                        this.checkout_new = *checked;
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child("Switch to it"),
                                )
                            },
                        ),
                )
            })
            .when_some(
                self.inputs.as_ref().map(|i| i.message.clone()).filter(|_| {
                    matches!(
                        open,
                        RefDialog::DescribeBranch { .. } | RefDialog::RewordLater { .. }
                    )
                }),
                |this, message| {
                    let label = if matches!(open, RefDialog::RewordLater { .. }) {
                        "New commit message"
                    } else {
                        "Branch description"
                    };
                    this.child(Textarea::new(&message).aria_label(label))
                },
            )
            .when_some(stash_input, |this, stash| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(Input::new(&stash).aria_label("Stash message"))
                        .when(stashing, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .text_sm()
                                    .child(
                                        Checkbox::new("refs.dialog.untracked")
                                            .checked(
                                                self.stash_options.include_untracked
                                                    && !only_staged,
                                            )
                                            .disabled(only_staged)
                                            .aria_label("Include untracked files")
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.stash_options.include_untracked = *checked;
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child("Include untracked files"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .text_sm()
                                    .child(
                                        Checkbox::new("refs.dialog.keep-staged")
                                            .checked(self.stash_options.keep_staged && !only_staged)
                                            .disabled(only_staged)
                                            .aria_label("Keep staged changes")
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.stash_options.keep_staged = *checked;
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child("Keep staged changes")
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(UiTheme::read(cx).colors.muted_foreground)
                                            .child("to try them on their own"),
                                    ),
                            )
                            .when(offer_only_staged, |this| {
                                this.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .text_sm()
                                        .child(
                                            Checkbox::new("refs.dialog.only-staged")
                                                .checked(only_staged)
                                                .aria_label("Only staged changes")
                                                .on_change(cx.listener(
                                                    |this, checked: &bool, _, cx| {
                                                        this.stash_options.only_staged = *checked;
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child("Only staged changes")
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(
                                                    UiTheme::read(cx).colors.muted_foreground,
                                                )
                                                .child("leave the rest as it is"),
                                        ),
                                )
                            })
                        }),
                )
            })
            .when_some(url_input, |this, url| {
                let input = Input::new(&url).aria_label("Remote URL");
                if editing_urls {
                    this.child(labelled_field("Fetch from", input, c.muted_foreground))
                } else if editing_submodule {
                    this.child(labelled_field("Clone from", input, c.muted_foreground))
                } else {
                    this.child(input)
                }
            })
            .when_some(submodule_branch_input, |this, branch| {
                this.child(labelled_field(
                    "Follow branch (optional)",
                    Input::new(&branch).aria_label("Branch"),
                    c.muted_foreground,
                ))
            })
            .when_some(push_url_input, |this, url| {
                this.child(labelled_field(
                    "Push to (optional)",
                    Input::new(&url).aria_label("Push URL"),
                    c.muted_foreground,
                ))
            })
            .when_some(submodule, |this, (folder, path, problem)| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .when_some(folder, |this, folder| {
                            this.child(Input::new(&folder).aria_label("Folder"))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(
                                    lucide(LucideIcon::Package)
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(c.muted_foreground),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(theme.fonts.mono.clone())
                                        .child(path),
                                ),
                        )
                        .when_some(problem, |this, problem| {
                            this.child(div().text_xs().text_color(c.destructive).child(problem))
                        }),
                )
            })
            .when_some(worktree, |this, (folder, hint, path, problem)| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().text_xs().text_color(c.muted_foreground).child(hint))
                        .when_some(folder, |this, folder| {
                            this.child(Input::new(&folder).aria_label("Folder"))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(
                                    lucide(LucideIcon::FolderGit2)
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(c.muted_foreground),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(theme.fonts.mono.clone())
                                        .child(path),
                                ),
                        )
                        .when_some(problem, |this, problem| {
                            this.child(div().text_xs().text_color(c.destructive).child(problem))
                        }),
                )
            })
            .when(!paths.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .children(paths),
                )
            })
            .when(matches!(open, RefDialog::Subtrees), |this| {
                this.child(self.render_subtrees(&theme, cx))
            })
            .when_some(
                self.tag_check
                    .as_ref()
                    .and_then(|c| c.as_ref().ok())
                    .filter(|_| matches!(open, RefDialog::CheckTag { .. })),
                |this, check| this.child(render_tag_check(check, &theme)),
            )
            .when_some(
                match (&open, &self.fetch_scope) {
                    (RefDialog::FetchBranches { .. }, Some(Ok(scope))) => {
                        Some(scope.available.clone())
                    }
                    _ => None,
                },
                |this, available| {
                    let all = self.fetch_all;
                    let (gone, followed_list, listed) = match &self.fetch_scope {
                        Some(Ok(scope)) => (
                            scope.gone.clone(),
                            scope.followed.clone(),
                            scope.listed_by_remote,
                        ),
                        _ => (Vec::new(), Vec::new(), false),
                    };
                    let followed = followed_list.len();
                    let chosen: std::collections::HashSet<String> =
                        self.fetch_chosen.iter().cloned().collect();
                    let remote = match &open {
                        RefDialog::FetchBranches { remote } => remote.clone(),
                        _ => String::new(),
                    };
                    let rows = available.into_iter().enumerate().map(|(i, branch)| {
                        let checked = all || chosen.contains(&branch);
                        let deleted = gone.contains(&branch);
                        let follows = followed_list.contains(&branch);
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(4.))
                            .text_sm()
                            .child(
                                Checkbox::new(SharedString::from(format!("refs.dialog.fetch.{i}")))
                                    .checked(checked)
                                    .disabled(all)
                                    .aria_label(branch.clone())
                                    .on_change(cx.listener({
                                        let branch = branch.clone();
                                        move |this, checked: &bool, _, cx| {
                                            this.choose_to_fetch(&branch, *checked, cx);
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme.fonts.mono.clone())
                                    .child(branch),
                            )
                            .when(deleted, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child("deleted on the remote"),
                                )
                            })
                            .when(follows && !deleted, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(if checked {
                                            c.muted_foreground
                                        } else {
                                            c.destructive
                                        })
                                        .child(if checked {
                                            "your branch follows it"
                                        } else {
                                            "your branch follows it: pulling it stops working"
                                        }),
                                )
                            })
                    });
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_sm()
                            .child(
                                Checkbox::new("refs.dialog.fetch.all")
                                    .checked(all)
                                    .aria_label("All branches")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.fetch_all = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child("All branches, new ones too"),
                    )
                    .child(
                        div()
                            .id("refs.dialog.fetch.list")
                            .max_h(px(240.))
                            .overflow_y_scroll()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(c.border)
                            .py(px(4.))
                            .children(rows),
                    )
                    .when(!all && listed, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .text_sm()
                                .child(
                                    Checkbox::new("refs.dialog.fetch.remove")
                                        .checked(self.fetch_remove_others)
                                        .aria_label(format!(
                                            "Also remove {remote}/ branches you leave out"
                                        ))
                                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                            this.fetch_remove_others = *checked;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(format!(
                                            "Also remove {remote}/ branches you leave out"
                                        ))
                                        .when(followed > 0, |this| {
                                            this.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(c.muted_foreground)
                                                    .child("Ones your branches follow stay."),
                                            )
                                        }),
                                ),
                        )
                    })
                },
            )
            .when_some(
                match &open {
                    RefDialog::MergeSeveral { candidates } => Some(candidates.clone()),
                    _ => None,
                },
                |this, candidates| {
                    let rows = candidates.into_iter().enumerate().map(|(i, name)| {
                        let checked = self.merge_chosen.contains(&name);
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(4.))
                            .text_sm()
                            .child(
                                Checkbox::new(SharedString::from(format!("refs.dialog.merge.{i}")))
                                    .checked(checked)
                                    .aria_label(name.clone())
                                    .on_change(cx.listener({
                                        let name = name.clone();
                                        move |this, checked: &bool, _, cx| {
                                            this.choose_for_merge(&name, *checked, cx);
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme.fonts.mono.clone())
                                    .child(name),
                            )
                    });
                    this.child(
                        div()
                            .id("refs.dialog.merge.list")
                            .max_h(px(240.))
                            .overflow_y_scroll()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(c.border)
                            .py(px(4.))
                            .children(rows),
                    )
                },
            )
            .when(matches!(open, RefDialog::Integrate { .. }), |this| {
                let selected = INTEGRATE_MODES
                    .iter()
                    .position(|(m, _)| *m == self.integrate_mode)
                    .map(|i| SharedString::from(i.to_string()));
                let mut group = ToggleGroup::new("refs.dialog.integrate")
                    .aria_label("How to bring it in")
                    .segmented(true)
                    .value(selected);
                for (i, (_, label)) in INTEGRATE_MODES.iter().enumerate() {
                    group = group.item(
                        ToggleGroupItem::new(
                            SharedString::from(format!("refs.dialog.integrate.{i}")),
                            i.to_string(),
                        )
                        .aria_label(*label)
                        .child(div().text_xs().child(*label)),
                    );
                }
                let view = cx.entity().downgrade();
                this.child(div().flex().child(group.on_change(move |next, _, cx| {
                    if let Some((mode, _)) = next
                        .first()
                        .and_then(|i| i.parse::<usize>().ok())
                        .and_then(|i| INTEGRATE_MODES.get(i))
                    {
                        let _ = view.update(cx, |view, cx| view.set_integrate_mode(*mode, cx));
                    }
                })))
            })
            .when_some(self.integrate_note(&open), |this, (note, conflicts)| {
                this.child(
                    div()
                        .id("refs.dialog.merge-outlook")
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_sm()
                        .text_color(if conflicts {
                            c.warning
                        } else {
                            c.muted_foreground
                        })
                        .child(
                            lucide(if conflicts {
                                LucideIcon::TriangleAlert
                            } else {
                                LucideIcon::GitMerge
                            })
                            .size(px(14.))
                            .flex_none()
                            .text_color(if conflicts {
                                c.warning
                            } else {
                                c.muted_foreground
                            }),
                        )
                        .child(div().flex_1().min_w_0().child(note)),
                )
            })
            .when_some(
                self.render_merge_options(&open, &current, cx),
                gpui_kit::ParentElement::child,
            )
            .when_some(
                match &open {
                    RefDialog::CopyToRemote { from, .. } => Some(from.clone()),
                    _ => None,
                },
                |this, from| {
                    let (remote_only, tags) = (self.copy_remote_only, self.copy_tags);
                    // `branches` names the remote-only branches row; the
                    // other is Tags.
                    let row = |id: &'static str, label: String, checked: bool, branches: bool| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_sm()
                            .child(
                                Checkbox::new(id)
                                    .checked(checked)
                                    .aria_label(label.clone())
                                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                        if branches {
                                            this.set_copy_choice(*checked, this.copy_tags, cx);
                                        } else {
                                            this.set_copy_choice(
                                                this.copy_remote_only,
                                                *checked,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(label)
                    };
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .when_some(from, |this, from| {
                                this.child(row(
                                    "refs.dialog.copy.remote-only",
                                    format!("Branches only on {from}"),
                                    remote_only,
                                    true,
                                ))
                            })
                            .child(row("refs.dialog.copy.tags", "Tags".to_owned(), tags, false)),
                    )
                },
            )
            .when_some(
                self.rewrite_choice(&open),
                |this, (label, hint, checked)| {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .text_sm()
                                    .child(
                                        Checkbox::new("refs.dialog.leave-out-rewritten")
                                            .checked(checked)
                                            .aria_label(label.clone())
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.leave_out_rewritten = *checked;
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child(label),
                            )
                            .child(div().text_xs().text_color(c.muted_foreground).child(hint)),
                    )
                },
            )
            .when_some(self.copies_choice(&open), |this, (label, hint, checked)| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .text_sm()
                                .child(
                                    Checkbox::new("refs.dialog.reapply-copies")
                                        .checked(checked)
                                        .aria_label(label.clone())
                                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                            if let Some(preview) = this.merge_preview.as_mut() {
                                                preview.reapply_copies = Some(*checked);
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(label),
                        )
                        .child(div().text_xs().text_color(c.muted_foreground).child(hint)),
                )
            })
            .when_some(
                self.keep_merges_choice(&open, &current),
                |this, (hint, kept)| {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .text_sm()
                                    .child(
                                        Checkbox::new("refs.dialog.keep-merges")
                                            .checked(kept)
                                            .aria_label("Keep merge commits")
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.keep_merges = *checked;
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child("Keep merge commits"),
                            )
                            .child(div().text_xs().text_color(c.muted_foreground).child(hint)),
                    )
                },
            )
            .child(
                Confirm::new(
                    "refs.dialog",
                    confirm,
                    |this: &mut Self, window, cx| {
                        this.dialog = None;
                        this.handle.close(window, cx);
                    },
                    Self::confirm,
                )
                .destructive(destructive)
                .enabled(can_confirm)
                .cancel_label(if matches!(open, RefDialog::CheckTag { .. }) {
                    "Close"
                } else {
                    "Cancel"
                })
                .footer(cx),
            );
        let this = cx.entity().downgrade();
        dialog("refs.dialog", &self.handle, popup, window, cx).on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |view, cx| {
                view.dialog = None;
                cx.notify();
            });
            true
        })
    }
}

/// What Copy Everything will push, from its plan.
fn copy_description(target: &str, from: Option<&str>, plan: &bonsai_git::CopyPlan) -> String {
    use std::fmt::Write as _;
    let count = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let mut text = if plan.tags.is_empty() {
        format!(
            "Pushes {} to {target}, as when moving to a new host.",
            count(plan.branch_count(), "branch", "branches")
        )
    } else {
        format!(
            "Pushes {} and {} to {target}, as when moving to a new host.",
            count(plan.branch_count(), "branch", "branches"),
            count(plan.tags.len(), "tag", "tags"),
        )
    };
    if let Some(from) = from {
        let _ = write!(text, " {from} is fetched first, so the copy is up to date");
        if plan.remote_only.is_empty() {
            text.push('.');
        } else {
            let _ = write!(
                text,
                ", and its {} not checked out here come along too.",
                count(plan.remote_only.len(), "branch", "branches")
            );
        }
    }
    if !plan.notes.is_empty() {
        text.push_str(" Notes go too.");
    }
    if plan.lfs {
        text.push_str(" Git LFS files go too.");
    }
    let _ = write!(
        text,
        " Nothing on {target} is deleted or forced: a branch or tag that differs there is left as it is, and named once the rest is copied."
    );
    text
}

/// What Join Histories will do, from its plan: which branches move, what
/// the first commit's change becomes, and what stays behind.
fn join_description(earlier: &str, plan: &bonsai_git::JoinPlan) -> String {
    use std::fmt::Write as _;
    let mut moving: Vec<String> = plan.branches.clone();
    if plan.detached_head {
        moving.push("the detached HEAD".to_owned());
    }
    let mut text = if moving.is_empty() {
        format!("This first commit gets {earlier} as its parent, so the two histories become one.")
    } else {
        format!(
            "The first commit of {} gets {earlier} as its parent, so the two histories become one.",
            join_names(&moving)
        )
    };
    if plan.commits == 1 {
        text.push_str(" It gets a new ID; its files, message and author stay the same.");
    } else {
        let _ = write!(
            text,
            " Its {} commits get new IDs; files, messages and authors stay the same.",
            plan.commits
        );
    }
    match plan.files_differ {
        0 => {
            let _ = write!(text, " Its files match {earlier}'s exactly.");
        }
        1 => {
            let _ = write!(
                text,
                " 1 file differs from {earlier}, so the first commit shows that change."
            );
        }
        n => {
            let _ = write!(
                text,
                " {n} files differ from {earlier}, so the first commit shows those changes."
            );
        }
    }
    if plan.signed > 0 {
        let _ = write!(
            text,
            " Signatures on {} are dropped.",
            if plan.signed == 1 {
                "1 commit".to_owned()
            } else {
                format!("{} commits", plan.signed)
            }
        );
    }
    if !plan.branches.is_empty() {
        text.push_str(" Branches already pushed need a force push.");
    }
    if !plan.left_behind.is_empty() {
        let _ = write!(
            text,
            " Left on the old commits: {}.",
            join_names(&plan.left_behind)
        );
    }
    text
}

fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, rest @ ..] if rest.len() > 1 => {
            format!("{first}, {second} and {} more", rest.len())
        }
        [first, second, third] => format!("{first}, {second} and {third}"),
        _ => names.join(", "),
    }
}

/// A stash's name in the sidebar and over its diff, and the branch it was
/// made on: Git's `On main: notes` reads as `notes`, with `main` beside it
/// in the sidebar. Git writes `(no branch)` for a stash made on a detached
/// HEAD, which reads as `detached HEAD`. The diff names only the stash, as
/// the strip under its title already says where it came from.
fn stash_title(message: &str) -> (String, Option<String>) {
    let branch = |branch: &str| {
        if branch == "(no branch)" {
            "detached HEAD".to_owned()
        } else {
            branch.to_owned()
        }
    };
    if let Some(rest) = message.strip_prefix("On ")
        && let Some((on, text)) = rest.split_once(": ")
    {
        return (text.to_owned(), Some(branch(on)));
    }
    if let Some(rest) = message.strip_prefix("WIP on ")
        && let Some((on, _)) = rest.split_once(": ")
    {
        return ("Untitled stash".to_owned(), Some(branch(on)));
    }
    (message.to_owned(), None)
}

impl RefsPanel {
    fn render_worktrees(
        &self,
        snapshot: &Snapshot,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let this = cx.entity().downgrade();
        let listed = snapshot.worktrees.iter().filter(|w| !w.bare).count();
        let listed = if listed <= 1 { 0 } else { listed };
        let mut list = div().flex().flex_col().child(
            div()
                .mt(px(12.))
                .flex()
                .items_center()
                .justify_between()
                .child(self.section_label("worktrees", "Worktrees", listed, cx))
                .child(
                    Button::new("refs.add-worktree")
                        .variant(ButtonVariant::Ghost)
                        .aria_label("New Worktree")
                        .child(
                            lucide(LucideIcon::Plus)
                                .size(px(12.))
                                .text_color(c.sidebar_foreground),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show(RefDialog::AddWorktree { branch: None }, cx);
                        })),
                ),
        );
        let main = snapshot
            .worktrees
            .iter()
            .find(|w| w.main)
            .map(|w| w.path.clone());
        // A repository with just its own work tree has nothing to list; the
        // heading's + is the way in.
        let alone = snapshot.worktrees.iter().filter(|w| !w.bare).count() <= 1;
        let shown = !self.collapsed_sections.contains("worktrees");
        for worktree in snapshot
            .worktrees
            .iter()
            .filter(|w| shown && !w.bare && !alone)
        {
            let current = self.lookups.current.contains(&worktree.path);
            let label = match (&worktree.branch, &worktree.head) {
                (Some(branch), _) => branch.clone(),
                (None, Some(head)) => format!("detached at {}", head.short()),
                (None, None) => "detached".to_owned(),
            };
            // The folder, unless it's the main one or named the usual way.
            let folder = worktree
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let usual = main.as_deref().is_some_and(|main| {
                worktree.main
                    || default_worktree_folder(main, worktree.branch.as_deref().unwrap_or(""))
                        == worktree.path
            });
            let missing = worktree_missing(worktree);
            let (icon, trailing) = if missing {
                (
                    LucideIcon::TriangleExclamationPoint,
                    Some("missing".to_owned()),
                )
            } else if worktree.locked.is_some() {
                (LucideIcon::Lock, (!usual).then_some(folder))
            } else {
                (LucideIcon::FolderGit2, (!usual).then_some(folder))
            };
            let mut item = SidebarItem::new(
                SharedString::from(format!("worktree:{}", worktree.path.display())),
                label,
            )
            .icon(lucide(icon).size(px(16.)).text_color(if missing {
                c.warning
            } else {
                c.sidebar_foreground
            }))
            .selected(current);
            if let Some(trailing) = trailing {
                item = item.trailing(
                    div()
                        .max_w(px(96.))
                        .truncate()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(trailing),
                );
            }
            if !current && !missing {
                let path = worktree.path.clone();
                item = item.on_activate(with(&this, move |_, _, cx| {
                    cx.emit(RefsEvent::OpenRepository(path.clone()));
                }));
            }
            let menu_worktree = worktree.clone();
            list = list.child(div().child(item).on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    let items = this.worktree_menu(&menu_worktree, current, cx);
                    this.set_menu(items, cx);
                }),
            ));
        }
        list
    }
}

impl RefsPanel {
    fn render_submodules(
        &self,
        snapshot: &Snapshot,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let this = cx.entity().downgrade();
        let root = self.root(cx);
        let stale = snapshot
            .submodules
            .iter()
            .any(|s| s.state != SubmoduleState::UpToDate);
        let header_button = |id: &'static str, label: &'static str, icon: LucideIcon| {
            Button::new(id)
                .variant(ButtonVariant::Ghost)
                .aria_label(label)
                .child(lucide(icon).size(px(12.)).text_color(c.sidebar_foreground))
        };
        let mut list = div().flex().flex_col().child(
            div()
                .mt(px(12.))
                .flex()
                .items_center()
                .justify_between()
                .child(self.section_label(
                    "submodules",
                    "Submodules",
                    snapshot.submodules.len(),
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .when(stale, |this| {
                            this.child(
                                header_button(
                                    "refs.update-submodules",
                                    "Update All Submodules",
                                    LucideIcon::RefreshCw,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.run_submodules(
                                            "Update submodules".to_owned(),
                                            |repository| repository.update_submodules(&[]),
                                            cx,
                                        );
                                    },
                                )),
                            )
                        })
                        .child(
                            header_button("refs.add-submodule", "Add Submodule", LucideIcon::Plus)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show(RefDialog::AddSubmodule, cx);
                                })),
                        ),
                ),
        );
        let shown = !self.collapsed_sections.contains("submodules");
        for submodule in snapshot.submodules.iter().filter(|_| shown) {
            let (icon, color, trailing) = match submodule.state {
                SubmoduleState::NotInitialized => (
                    LucideIcon::PackageOpen,
                    c.muted_foreground,
                    "not cloned".to_owned(),
                ),
                SubmoduleState::UpToDate => (
                    LucideIcon::Package,
                    c.sidebar_foreground,
                    submodule
                        .describe
                        .clone()
                        .filter(|d| !d.starts_with("heads/"))
                        .unwrap_or_else(|| submodule.oid.short().to_string()),
                ),
                SubmoduleState::OtherCommit => (
                    LucideIcon::Package,
                    c.warning,
                    format!("at {}", submodule.oid.short()),
                ),
                SubmoduleState::Conflicted => (
                    LucideIcon::TriangleExclamationPoint,
                    c.destructive,
                    "conflicted".to_owned(),
                ),
            };
            let mut item = SidebarItem::new(
                SharedString::from(format!("submodule:{}", submodule.path.display())),
                submodule.path.display().to_string(),
            )
            .icon(lucide(icon).size(px(16.)).text_color(color))
            .trailing(
                div()
                    .max_w(px(96.))
                    .truncate()
                    .text_xs()
                    .text_color(if submodule.state == SubmoduleState::OtherCommit {
                        c.warning
                    } else {
                        c.muted_foreground
                    })
                    .child(trailing),
            );
            if submodule.state == SubmoduleState::NotInitialized {
                let path = submodule.path.clone();
                item = item.on_activate(with(&this, move |view, _, cx| {
                    let path = path.clone();
                    view.run_submodules(
                        format!("Clone submodule {}", path.display()),
                        move |repository| repository.update_submodules(&[path]),
                        cx,
                    );
                }));
            } else {
                let absolute = root.join(&submodule.path);
                item = item.on_activate(with(&this, move |_, _, cx| {
                    cx.emit(RefsEvent::OpenRepository(absolute.clone()));
                }));
            }
            let menu_submodule = submodule.clone();
            list = list.child(div().child(item).on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    let items = this.submodule_menu(&menu_submodule, cx);
                    this.set_menu(items, cx);
                }),
            ));
        }
        list
    }
}

/// `vendor-lib` for `https://example.com/team/vendor-lib.git`.
fn submodule_folder(url: &str) -> String {
    url.trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(".git")
        .to_owned()
}

/// `../orchard-feature-login` for branch `feature/login` of `.../orchard`.
pub(crate) fn default_worktree_folder(main: &Path, branch: &str) -> PathBuf {
    let name = main.file_name().unwrap_or_default().to_string_lossy();
    let branch = branch.replace(['/', '\\'], "-");
    let folder = if branch.is_empty() {
        format!("{name}-worktree")
    } else {
        format!("{name}-{branch}")
    };
    main.parent().unwrap_or(main).join(folder)
}

/// A menu click handler that updates the panel.
fn with(
    this: &WeakEntity<RefsPanel>,
    f: impl Fn(&mut RefsPanel, &mut Window, &mut Context<RefsPanel>) + 'static,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    let this = this.clone();
    move |_, window, cx| {
        let _ = this.update(cx, |view, cx| f(view, window, cx));
    }
}

fn show(
    this: &WeakEntity<RefsPanel>,
    dialog: RefDialog,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    with(this, move |view, _, cx| view.show(dialog.clone(), cx))
}

fn copy_item(name: String) -> MenuItem {
    MenuItem::new("refs.copy", "Copy Name")
        .icon(LucideIcon::Copy)
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone())))
}

impl RefsPanel {
    /// A section heading that folds its section away on click, showing
    /// how many items it holds while folded.
    fn section_label(
        &self,
        key: &'static str,
        label: &'static str,
        count: usize,
        cx: &Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let collapsed = self.collapsed_sections.contains(key);
        div()
            .id(SharedString::from(format!("refs.section.{key}")))
            .flex_1()
            .min_w_0()
            .cursor_pointer()
            .child(
                sidebar_group_label(label, cx)
                    .gap(px(4.))
                    .child(
                        lucide(if collapsed {
                            LucideIcon::ChevronRight
                        } else {
                            LucideIcon::ChevronDown
                        })
                        .size(px(10.))
                        .text_color(c.muted_foreground),
                    )
                    .when(collapsed && count > 0, |this| {
                        this.child(
                            div()
                                .px(px(5.))
                                .rounded(px(6.))
                                .bg(c.muted)
                                .child(count.to_string()),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_section(key, cx);
            }))
            .into_any_element()
    }

    /// Folds or unfolds a sidebar section.
    pub fn toggle_section(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key);
        }
        cx.notify();
    }
}

/// A panel's dialogs, drawn by the window rather than in the sidebar: their
/// commands work with it closed, and a dialog stays as it is while the
/// sidebar opens or closes.
pub(crate) struct RefsDialogs(Entity<RefsPanel>);

impl RefsDialogs {
    pub(crate) fn new(panel: Entity<RefsPanel>, cx: &mut Context<Self>) -> Self {
        panel.update(cx, |panel, _| panel.dialogs_apart = true);
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        Self(panel)
    }
}

impl Render for RefsDialogs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0.update(cx, |panel, cx| {
            panel.render_open_dialog(window, cx).into_any_element()
        })
    }
}

impl RefsPanel {
    /// The dialog, opened first if it was asked for.
    fn render_open_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.ensure_inputs(window, cx);
        if self.open_requested {
            self.open_requested = false;
            self.prepare_inputs(window, cx);
            self.handle.open(window, cx);
        }
        self.render_dialog(window, cx)
    }
}

impl Render for RefsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let icon = |name: LucideIcon| lucide(name).size(px(16.)).text_color(c.sidebar_foreground);
        // Borrowed from the model, not copied: the rows' menus read it again
        // when they open.
        let snapshot = self.snapshot(cx);
        let mut list = div().flex().flex_col();
        if let Some(snapshot) = snapshot {
            let this = cx.entity().downgrade();
            list = list.child(
                div()
                    .mt(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.section_label("branches", "Branches", snapshot.branches.len(), cx))
                    .child(
                        Button::new("refs.add-branch")
                            .variant(ButtonVariant::Ghost)
                            .aria_label("New Branch")
                            .child(
                                lucide(LucideIcon::Plus)
                                    .size(px(12.))
                                    .text_color(c.sidebar_foreground),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show(RefDialog::CreateBranch { start: None }, cx);
                            })),
                    ),
            );
            for (m, moved) in bonsai_git::defaults_moved(snapshot).into_iter().enumerate() {
                let action = moved.action();
                list = list.child(
                    div()
                        .mx(px(8.))
                        .mb(px(6.))
                        .p(px(8.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.background)
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .text_xs()
                        .child(format!(
                            "{} renamed its default branch from {} to {}. {} still tracks {}/{}.",
                            moved.remote,
                            moved.old,
                            moved.new,
                            moved.branch,
                            moved.remote,
                            moved.old
                        ))
                        .child(
                            div().flex().child(
                                Button::new(("refs.follow-default", m))
                                    .variant(ButtonVariant::Outline)
                                    .size(gpuicn::ButtonSize::Sm)
                                    .label(if moved.renames() {
                                        format!("Rename to {}", moved.new)
                                    } else {
                                        format!("Track {}/{}", moved.remote, moved.new)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let moved = moved.clone();
                                        this.run(
                                            action.clone(),
                                            move |repository| {
                                                repository.follow_default_branch(&moved)
                                            },
                                            cx,
                                        );
                                    })),
                            ),
                        ),
                );
            }
            let shown = !self.collapsed_sections.contains("branches");
            let current = self.current_branch(cx);
            for branch in snapshot.branches.iter().filter(|_| shown) {
                let mut item = SidebarItem::new(
                    SharedString::from(format!("branch:{}", branch.name)),
                    branch.name.clone(),
                )
                .icon(icon(
                    if !branch.is_head && self.lookups.hidden_heads.contains(&branch.name) {
                        LucideIcon::EyeOff
                    } else {
                        LucideIcon::GitBranch
                    },
                ))
                .selected(branch.is_head);
                let counts = branch.upstream.as_ref().and_then(|upstream| {
                    if upstream.gone {
                        Some("gone".to_owned())
                    } else if upstream.ahead > 0 || upstream.behind > 0 {
                        Some(
                            [
                                (upstream.ahead > 0).then(|| format!("↑{}", upstream.ahead)),
                                (upstream.behind > 0).then(|| format!("↓{}", upstream.behind)),
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" "),
                        )
                    } else {
                        None
                    }
                });
                let pull = self
                    .pulls
                    .as_ref()
                    .and_then(|(pulls, _)| pulls.read(cx).badge(&branch.name).cloned());
                if counts.is_some() || pull.is_some() {
                    let pull = pull.map(|pull| {
                        let number = pull.number;
                        let color = if pull.draft {
                            c.muted_foreground
                        } else {
                            c.sidebar_foreground
                        };
                        let tip = format!(
                            "{}Pull request #{}: {}",
                            if pull.draft { "Draft " } else { "" },
                            pull.number,
                            pull.title
                        );
                        div()
                            .id(SharedString::from(format!("branch-pull:{}", branch.name)))
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .px(px(4.))
                            .rounded(px(4.))
                            .text_xs()
                            .text_color(color)
                            .hover(|this| this.bg(c.sidebar_accent))
                            .tooltip(move |_, cx| {
                                crate::ui::tooltip::text_tooltip(tip.clone().into(), cx)
                            })
                            .on_click(with(&this, move |_, _, cx| {
                                cx.stop_propagation();
                                cx.emit(RefsEvent::ShowPullRequest(number));
                            }))
                            .child(
                                lucide(if pull.draft {
                                    LucideIcon::GitPullRequestDraft
                                } else {
                                    LucideIcon::GitPullRequest
                                })
                                .size(px(11.))
                                .text_color(color),
                            )
                            .child(format!("#{number}"))
                    });
                    item = item.trailing(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .children(pull)
                            .when_some(counts, |this, counts| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(c.sidebar_foreground)
                                        .child(counts),
                                )
                            }),
                    );
                }
                if let Some(worktree) = self.worktree_of(&branch.name, snapshot) {
                    let path = worktree.path.clone();
                    if branch.upstream.is_none() {
                        item = item.trailing(
                            lucide(LucideIcon::FolderGit2)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        );
                    }
                    item = item.on_activate(with(&this, move |_, _, cx| {
                        cx.emit(RefsEvent::OpenRepository(path.clone()));
                    }));
                } else if !branch.is_head {
                    let target = Checkout::Branch(branch.name.clone());
                    item = item.on_activate(with(&this, move |view, _, cx| {
                        view.checkout(target.clone(), cx);
                    }));
                }
                let description = snapshot.descriptions.get(&branch.name).cloned();
                // Dropping a branch here, or this one elsewhere, merges or
                // rebases when one of the two is the current branch.
                let accepts = {
                    let name = branch.name.clone();
                    let is_head = branch.is_head;
                    let current = current.clone();
                    move |dragged: &DraggedBranch| {
                        dragged.revision != name
                            && (is_head || current.as_deref() == Some(dragged.revision.as_str()))
                    }
                };
                let drop_target = branch.name.clone();
                let menu_name = branch.name.clone();
                let drop_view = this.clone();
                let accent = c.sidebar_accent;
                list = list.child(
                    div()
                        .id(SharedString::from(format!("branch-row:{}", branch.name)))
                        .rounded(px(6.))
                        .on_drag(
                            DraggedBranch {
                                revision: branch.name.clone(),
                            },
                            |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                        )
                        .drag_over::<DraggedBranch>(move |style, dragged, _, _| {
                            if accepts(dragged) {
                                style.bg(accent)
                            } else {
                                style
                            }
                        })
                        .on_drop(move |dragged: &DraggedBranch, _, cx| {
                            let _ = drop_view.update(cx, |view, cx| {
                                view.drop_branch(&dragged.revision, &drop_target, cx);
                            });
                        })
                        .child(item)
                        .when_some(description, |row, text| {
                            row.tooltip(move |_, cx| {
                                crate::ui::tooltip::text_tooltip(text.clone().into(), cx)
                            })
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                let name = menu_name.clone();
                                this.set_ref_menu(
                                    menu_name.clone(),
                                    format!("refs/heads/{menu_name}"),
                                    move |this, cx| {
                                        this.ref_menu(cx, |this, snapshot, cx| {
                                            let branch = snapshot
                                                .branches
                                                .iter()
                                                .find(|b| b.name == name)?;
                                            Some(this.local_menu(branch, snapshot, cx))
                                        })
                                    },
                                    cx,
                                );
                            }),
                        ),
                );
            }

            // Only the main worktree: the section would be an empty
            // heading. A branch's menu still offers Check Out in New
            // Worktree.
            if snapshot.worktrees.iter().filter(|w| !w.bare).count() > 1 {
                list = list.child(self.render_worktrees(snapshot, cx));
            }
            if !snapshot.submodules.is_empty() {
                list = list.child(self.render_submodules(snapshot, cx));
            }

            let remotes = &self.lookups.remotes;
            list = list.child(
                div()
                    .mt(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.section_label("remotes", "Remotes", remotes.len(), cx))
                    .child(
                        Button::new("refs.add-remote")
                            .variant(ButtonVariant::Ghost)
                            .aria_label("Add Remote")
                            .child(
                                lucide(LucideIcon::Plus)
                                    .size(px(12.))
                                    .text_color(c.sidebar_foreground),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show(RefDialog::AddRemote, cx);
                            })),
                    ),
            );
            let shown = !self.collapsed_sections.contains("remotes");
            for rows in remotes.iter().filter(|_| shown) {
                let remote = rows.name.as_str();
                let collapsed = self.collapsed_remotes.contains(remote);
                let key = remote.to_owned();
                let menu_remote = remote.to_owned();
                list = list.child(
                    div()
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                let items = this.remote_header_menu(&menu_remote, cx);
                                this.set_menu(items, cx);
                            }),
                        )
                        .child(
                            SidebarItem::new(
                                SharedString::from(format!("remote:{remote}")),
                                remote.to_owned(),
                            )
                            .icon(icon(if collapsed {
                                LucideIcon::ChevronRight
                            } else {
                                LucideIcon::ChevronDown
                            }))
                            .when(snapshot.push_default.as_deref() == Some(remote), |item| {
                                // Where pushes go, when they don't go to
                                // each branch's upstream.
                                item.trailing(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.))
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(lucide(LucideIcon::ArrowUp).size(px(12.)))
                                        .child("push"),
                                )
                            })
                            .on_activate(with(
                                &this,
                                move |view, _, cx| {
                                    if !view.collapsed_remotes.remove(&key) {
                                        view.collapsed_remotes.insert(key.clone());
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                );
                if collapsed {
                    continue;
                }
                for (branch, hidden) in &rows.branches {
                    let target = self.remote_checkout(remote, branch);
                    let (r, b) = (remote.to_owned(), branch.clone());
                    list = list.child(
                        div()
                            .id(SharedString::from(format!(
                                "remote-branch-row:{remote}/{branch}"
                            )))
                            .pl(px(16.))
                            .on_drag(
                                DraggedBranch {
                                    revision: format!("{remote}/{branch}"),
                                },
                                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                            )
                            .child(
                                SidebarItem::new(
                                    SharedString::from(format!("remote-branch:{remote}/{branch}")),
                                    branch.clone(),
                                )
                                .icon(icon(if *hidden {
                                    LucideIcon::EyeOff
                                } else {
                                    LucideIcon::Cloud
                                }))
                                .on_activate(with(
                                    &this,
                                    move |view, _, cx| {
                                        view.checkout(target.clone(), cx);
                                    },
                                )),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _, _, cx| {
                                    let (r, b) = (r.clone(), b.clone());
                                    this.set_ref_menu(
                                        format!("{r}/{b}"),
                                        format!("refs/remotes/{r}/{b}"),
                                        move |this, cx| this.remote_menu(&r, &b, cx),
                                        cx,
                                    );
                                }),
                            ),
                    );
                }
            }

            if !snapshot.tags.is_empty() {
                list = list.child(div().h(px(12.))).child(self.section_label(
                    "tags",
                    "Tags",
                    snapshot.tags.len(),
                    cx,
                ));
            }
            let shown = !self.collapsed_sections.contains("tags");
            for tag in snapshot.tags.iter().filter(|_| shown) {
                let name = tag.name.clone();
                list = list.child(
                    div()
                        .child(
                            SidebarItem::new(
                                SharedString::from(format!("tag:{}", tag.name)),
                                tag.name.clone(),
                            )
                            .icon(icon(
                                if self.lookups.hidden_tags.contains(&tag.name) {
                                    LucideIcon::EyeOff
                                } else {
                                    LucideIcon::Tag
                                },
                            )),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                let tag = name.clone();
                                this.set_ref_menu(
                                    name.clone(),
                                    format!("refs/tags/{name}"),
                                    move |this, cx| {
                                        this.ref_menu(cx, |this, snapshot, cx| {
                                            Some(this.tag_menu(&tag, snapshot, cx))
                                        })
                                    },
                                    cx,
                                );
                            }),
                        ),
                );
            }

            list = list.child(
                div()
                    .mt(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.section_label("stashes", "Stashes", snapshot.stashes.len(), cx))
                    .child(
                        Button::new("refs.add-stash")
                            .variant(ButtonVariant::Ghost)
                            .aria_label("Stash Changes")
                            .child(
                                lucide(LucideIcon::Plus)
                                    .size(px(12.))
                                    .text_color(c.sidebar_foreground),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show(RefDialog::StashChanges, cx);
                            })),
                    ),
            );
            let shown = !self.collapsed_sections.contains("stashes");
            for stash in snapshot.stashes.iter().filter(|_| shown) {
                let (menu_stash, view_stash) = (stash.clone(), stash.clone());
                list = list.child(
                    div()
                        .child(
                            SidebarItem::new(
                                SharedString::from(format!("stash:{}", stash.oid)),
                                stash_title(&stash.message).0,
                            )
                            .icon(icon(LucideIcon::Archive))
                            .when_some(stash_title(&stash.message).1, |item, branch| {
                                item.trailing(
                                    div()
                                        .max_w(px(96.))
                                        .truncate()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(branch),
                                )
                            })
                            .on_activate(with(
                                &this,
                                move |panel, _, cx| {
                                    panel.view_stash(&view_stash, cx);
                                },
                            )),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                let items = this.stash_menu(&menu_stash, cx);
                                this.set_menu(items, cx);
                            }),
                        ),
                );
            }
        }
        // Rows set the menu's entries as a right press bubbles up from them.
        // Clearing them first, as the press comes down, keeps a heading or
        // gap from reopening the last row's menu.
        let list = div()
            .capture_any_mouse_down(
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, cx| {
                    if event.button == MouseButton::Right {
                        this.set_menu(Vec::new(), cx);
                    }
                }),
            )
            .child(list);
        div()
            .child(context_menu(&self.menu, "Branch actions", list))
            .children((!self.dialogs_apart).then(|| self.render_open_dialog(window, cx)))
    }
}

/// Whether a linked worktree's folder is gone. Git marks it prunable, but
/// not when it's locked.
fn worktree_missing(worktree: &Worktree) -> bool {
    worktree.prunable || (!worktree.main && !worktree.bare && !worktree.path.exists())
}

/// What Sync Tags will do, or why it can't yet.
fn tag_sync_description(
    remote: &str,
    sync: Option<&Result<bonsai_git::TagSync, String>>,
) -> String {
    const SHOWN: usize = 8;
    let list = |names: &[String]| {
        let mut text = names
            .iter()
            .take(SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if names.len() > SHOWN {
            let _ = std::fmt::Write::write_fmt(
                &mut text,
                format_args!(" and {} more", names.len() - SHOWN),
            );
        }
        text
    };
    let count = |n: usize| {
        if n == 1 {
            "1 tag".to_owned()
        } else {
            format!("{n} tags")
        }
    };
    match sync {
        None => format!("Asking {remote} which tags it has…"),
        Some(Err(error)) => format!("Bonsai couldn't ask {remote} for its tags. {error}"),
        Some(Ok(sync)) => {
            let mut lines = Vec::new();
            if !sync.only_here.is_empty() {
                lines.push(format!(
                    "Push {} only here: {}.",
                    count(sync.only_here.len()),
                    list(&sync.only_here)
                ));
            }
            if !sync.only_there.is_empty() {
                lines.push(format!(
                    "Fetch {} only on {remote}: {}.",
                    count(sync.only_there.len()),
                    list(&sync.only_there)
                ));
            }
            if !sync.different.is_empty() {
                lines.push(if sync.different.len() == 1 {
                    format!(
                        "1 tag points somewhere else on {remote}, so it stays as it is on both sides: {}.",
                        list(&sync.different)
                    )
                } else {
                    format!(
                        "{} point somewhere else on {remote}, so they stay as they are on both sides: {}.",
                        count(sync.different.len()),
                        list(&sync.different)
                    )
                });
            }
            if lines.is_empty() {
                format!("Your tags and {remote}'s already match.")
            } else {
                lines.join("\n\n")
            }
        }
    }
}

/// `a`, `a and b`, or `a, b and c`.
fn list_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Remote, RemoteBranch, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    #[test]
    fn names_a_branch_after_a_commit_title() {
        let name = |title| branch_name_from_title(title, 50);
        assert_eq!(name("Fix the sync bar"), "fix-the-sync-bar");
        assert_eq!(
            name("feat(api): Add `push --force` (#12)"),
            "feat-api-add-push-force-12"
        );
        assert_eq!(name("  ...  "), "");
        assert_eq!(
            name("Read every account's inbox in the background"),
            "read-every-account-s-inbox-in"
        );
        assert_eq!(
            branch_name_from_title("Internationalization everywhere", 25),
            "internationalization"
        );
    }

    fn worktree(path: &Path, branch: Option<&str>) -> Worktree {
        Worktree {
            path: path.to_path_buf(),
            head: None,
            branch: branch.map(str::to_owned),
            bare: false,
            main: false,
            locked: None,
            prunable: false,
        }
    }

    fn snapshot_with(worktrees: Vec<Worktree>, hidden: &[&str]) -> Snapshot {
        Snapshot {
            head: Head::Detached {
                oid: Oid::new("a".repeat(40)),
            },
            changes: Vec::new(),
            branches: Vec::new(),
            remote_branches: Vec::new(),
            tags: Vec::new(),
            remotes: Vec::new(),
            stashes: Vec::new(),
            worktrees,
            submodules: Vec::new(),
            operation: None,
            resolved_conflicts: Vec::new(),
            descriptions: std::collections::BTreeMap::new(),
            push_default: None,
            remote_heads: std::collections::BTreeMap::new(),
            hidden: hidden.iter().map(|r| (*r).to_owned()).collect(),
            skipped: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            edits: 0,
        }
    }

    /// The lookups answer as searching the snapshot on each frame did.
    #[test]
    fn row_lookups_match_searching_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        let feature = dir.path().join("feature");
        let other = dir.path().join("other");
        for folder in [&main, &feature, &other] {
            std::fs::create_dir(folder).unwrap();
        }
        // This worktree reached through a link, and listed by its real path.
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&main, &link).unwrap();
        #[cfg(not(unix))]
        let link = main.clone();
        let mut snapshot = snapshot_with(
            vec![
                worktree(&main, Some("main")),
                worktree(&feature, Some("feature")),
                // Checked out twice (`--force`): the first listed wins.
                worktree(&other, Some("feature")),
                worktree(&dir.path().join("gone"), Some("gone")),
                worktree(&other, None),
            ],
            &[
                "refs/heads/feature",
                "refs/remotes/origin/team/x",
                "refs/tags/v1",
            ],
        );
        let oid = || Oid::new("b".repeat(40));
        snapshot.branches = ["main", "team/x"]
            .map(|name| Branch {
                name: name.to_owned(),
                oid: oid(),
                is_head: false,
                push: None,
                upstream: None,
            })
            .to_vec();
        snapshot.remotes = ["upstream", "origin"]
            .map(|name| Remote {
                name: name.to_owned(),
                fetch_url: None,
                push_url: None,
                more_push_urls: 0,
                renamed_default_from: None,
            })
            .to_vec();
        // `origin/team` is a remote only its branch names.
        snapshot.remote_branches = [
            ("origin", "HEAD"),
            ("origin", "team/x"),
            ("origin/team", "x"),
            ("origin", "main"),
            ("origin", "y"),
        ]
        .map(|(remote, name)| RemoteBranch {
            remote: remote.to_owned(),
            name: name.to_owned(),
            oid: oid(),
        })
        .to_vec();
        let lookups = RowLookups::new(Some(&snapshot), &link);
        let root = canonical(&link);
        for branch in ["main", "feature", "gone", "missing"] {
            let searched = snapshot
                .worktrees
                .iter()
                .find(|w| w.branch.as_deref() == Some(branch) && canonical(&w.path) != root)
                .map(|w| w.path.clone());
            assert_eq!(lookups.elsewhere.get(branch).cloned(), searched, "{branch}");
        }
        for worktree in &snapshot.worktrees {
            assert_eq!(
                lookups.current.contains(&worktree.path),
                canonical(&worktree.path) == root,
                "{}",
                worktree.path.display()
            );
        }
        for name in ["feature", "main", "v1"] {
            let full = format!("refs/heads/{name}");
            assert_eq!(
                lookups.hidden_heads.contains(name),
                snapshot.hidden.contains(&full)
            );
            let full = format!("refs/tags/{name}");
            assert_eq!(
                lookups.hidden_tags.contains(name),
                snapshot.hidden.contains(&full)
            );
        }
        for name in ["main", "team/x", "y"] {
            assert_eq!(
                lookups.local_branches.contains(name),
                snapshot.branches.iter().any(|b| b.name == name),
                "{name}"
            );
        }
        // The remotes and their rows, as the sidebar gathered them.
        let mut remotes: Vec<&str> = snapshot.remotes.iter().map(|r| r.name.as_str()).collect();
        for branch in &snapshot.remote_branches {
            if !remotes.contains(&branch.remote.as_str()) {
                remotes.push(&branch.remote);
            }
        }
        let searched: Vec<RemoteRows> = remotes
            .into_iter()
            .map(|remote| RemoteRows {
                name: remote.to_owned(),
                branches: snapshot
                    .remote_branches
                    .iter()
                    .filter(|b| b.remote == remote && b.name != "HEAD")
                    .map(|b| {
                        let full = format!("refs/remotes/{remote}/{}", b.name);
                        (b.name.clone(), snapshot.hidden.contains(&full))
                    })
                    .collect(),
            })
            .collect();
        assert_eq!(lookups.remotes, searched);
        assert_eq!(
            lookups.remotes[1].branches,
            [
                ("team/x".to_owned(), true),
                ("main".to_owned(), false),
                ("y".to_owned(), false)
            ]
        );
        assert_eq!(RowLookups::new(None, &link), RowLookups::default());
    }

    #[test]
    fn stash_titles_drop_gits_prefix() {
        assert_eq!(
            stash_title("On main: half-done notes"),
            ("half-done notes".to_owned(), Some("main".to_owned()))
        );
        assert_eq!(
            stash_title("WIP on fix/a: 1a2b3c4 Fix it"),
            ("Untitled stash".to_owned(), Some("fix/a".to_owned()))
        );
        assert_eq!(stash_title("autostash"), ("autostash".to_owned(), None));
        // A stash made on a detached HEAD.
        assert_eq!(
            stash_title("WIP on (no branch): 1a2b3c4 Fix it"),
            (
                "Untitled stash".to_owned(),
                Some("detached HEAD".to_owned())
            )
        );
        assert_eq!(
            stash_title("On (no branch): spike"),
            ("spike".to_owned(), Some("detached HEAD".to_owned()))
        );
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let g = Git::locate(None).unwrap();
        g.run(&g.command(args.iter().copied()).cwd(dir)).unwrap();
    }

    fn head(model: &Entity<RepositoryModel>, cx: &mut gpui_kit::VisualTestContext) -> String {
        model.read_with(cx, |model, _| match &model.snapshot().unwrap().head {
            Head::Branch { name, .. } => name.clone(),
            Head::Detached { .. } => "detached".to_owned(),
        })
    }

    #[gpui_kit::test]
    fn follow_up_dialogs_stash_before_switching_and_force_deletes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["switch", "-qc", "other"]);
        std::fs::write(root.join("a.txt"), "2").unwrap();
        git(root, &["commit", "-qam", "other"]);
        git(root, &["switch", "-q", "main"]);
        std::fs::write(root.join("a.txt"), "local").unwrap();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            panel.checkout(Checkout::Branch("other".into()), cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.dialog(),
                Some(&RefDialog::CheckoutBlocked {
                    target: Checkout::Branch("other".into()),
                    blocker: CheckoutBlocker::LocalChanges(vec!["a.txt".into()]),
                })
            );
        });
        assert_eq!(head(&model, cx), "main");
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(head(&model, cx), "other");
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().stashes.len(), 1);
        });

        // `work` has a commit no other branch has.
        git(root, &["switch", "-qc", "work"]);
        std::fs::write(root.join("b.txt"), "b").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "work"]);
        git(root, &["switch", "-q", "main"]);
        model.update(cx, super::super::repository::RepositoryModel::refresh);
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.delete_branch("work".into(), false, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.dialog(),
                Some(&RefDialog::DeleteBranch {
                    name: "work".into(),
                    unmerged: true,
                })
            );
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            let names: Vec<&str> = model
                .snapshot()
                .unwrap()
                .branches
                .iter()
                .map(|b| b.name.as_str())
                .collect();
            assert_eq!(names, ["main", "other"]);
        });

        // New branch through the dialog, validated as typed.
        panel.update(cx, |panel, cx| {
            panel.show(RefDialog::CreateBranch { start: None }, cx);
        });
        cx.run_until_parked();
        let name = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().name.clone());
        name.update_in(cx, |input, window, cx| {
            input.set_value("bad name", window, cx);
        });
        panel.read_with(cx, |panel, cx| assert!(!panel.can_confirm(cx)));
        name.update_in(cx, |input, window, cx| input.set_value("fresh", window, cx));
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(head(&model, cx), "fresh");
    }

    #[gpui_kit::test]
    fn dropping_a_branch_merges_or_rebases_it(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["switch", "-qc", "feature"]);
        std::fs::write(root.join("b.txt"), "b").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "feature"]);
        git(root, &["switch", "-qc", "other", "main"]);
        git(root, &["switch", "-q", "main"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        // Neither branch is the current one: nothing to do.
        panel.update(cx, |panel, cx| panel.drop_branch("feature", "other", cx));
        panel.read_with(cx, |panel, _| assert_eq!(panel.dialog(), None));

        // The current branch dropped onto another brings that one in, the
        // same as dropping it onto the current branch.
        panel.update(cx, |panel, cx| panel.drop_branch("main", "feature", cx));
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.dialog(),
                Some(&RefDialog::Integrate {
                    revision: "feature".into()
                })
            );
        });
        panel.update(cx, |panel, cx| {
            panel.set_integrate_mode(IntegrateMode::Rebase, cx);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        // main had nothing of its own, so it now sits on feature.
        assert!(root.join("b.txt").exists());
        assert_eq!(head(&model, cx), "main");

        panel.update(cx, |panel, cx| panel.drop_branch("other", "main", cx));
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.integrate_mode, IntegrateMode::Merge);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().changes.len(), 0);
        });
    }

    #[gpui_kit::test]
    fn rebasing_onto_a_rewritten_branch_leaves_its_old_commits_out(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        let commit = |file: &str, text: &str, message: &str| {
            std::fs::write(root.join(file), text).unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-qm", message]);
        };
        commit("a.txt", "a", "base");
        commit("b.txt", "b", "B");
        git(root, &["switch", "-qc", "feature"]);
        commit("d.txt", "d", "D");
        git(root, &["switch", "-q", "main"]);
        git(root, &["reset", "-q", "--hard", "HEAD~1"]);
        git(root, &["cherry-pick", "feature~1"]);
        std::fs::write(root.join("b.txt"), "b2").unwrap();
        git(root, &["commit", "-qa", "--amend", "--no-edit"]);
        git(root, &["switch", "-q", "feature"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        panel.update(cx, |panel, cx| panel.drop_branch("main", "feature", cx));
        panel.update(cx, |panel, cx| {
            panel.set_integrate_mode(IntegrateMode::Rebase, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            let open = panel.dialog().unwrap().clone();
            let (label, hint, checked) = panel.rewrite_choice(&open).unwrap();
            assert_eq!(label, "Leave out 1 old commit of main");
            assert_eq!(
                hint,
                "main was rewritten since this branch started from it. \u{201c}B\u{201d} is an old copy it no longer has; unchecked, it's replayed as this branch's own."
            );
            assert!(checked);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(root)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout), "D\nB\nbase\n");
    }

    #[gpui_kit::test]
    fn merges_taking_their_lines_when_chosen(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["switch", "-qc", "clash"]);
        std::fs::write(root.join("a.txt"), "theirs\n").unwrap();
        git(root, &["commit", "-qam", "clash"]);
        git(root, &["switch", "-q", "main"]);
        std::fs::write(root.join("a.txt"), "mine\n").unwrap();
        git(root, &["commit", "-qam", "mine"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| panel.drop_branch("clash", "main", cx));
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            panel.merge_options.prefer = Some(bonsai_git::Side::Theirs);
            let open = panel.dialog().unwrap().clone();
            assert_eq!(
                panel.integrate_note(&open),
                Some((
                    "Conflicts in a.txt: clashing edits take theirs, though a deleted or renamed file can still stop the merge".to_owned(),
                    true
                ))
            );
            assert_eq!(
                merge_options_summary(panel.merge_options, true),
                "Take theirs"
            );
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "theirs\n"
        );
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().changes.len(), 0);
        });

        // A choice for one merge: the next dialog starts afresh.
        panel.update(cx, |panel, cx| panel.drop_branch("clash", "main", cx));
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.merge_options, bonsai_git::MergeOptions::default());
        });
    }

    #[gpui_kit::test]
    fn edits_a_remotes_push_url_apart_from_its_url(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        git(
            root,
            &["remote", "add", "origin", "https://example.com/a.git"],
        );
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        let config = |key: &str| {
            let output = std::process::Command::new("git")
                .args(["config", "--get-all", key])
                .current_dir(root)
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let edit = |push_url: Option<&str>| RefDialog::EditRemoteUrl {
            name: "origin".into(),
            url: "https://example.com/a.git".into(),
            push_url: push_url.map(str::to_owned),
            more_push_urls: 0,
        };

        panel.update(cx, |panel, cx| panel.show(edit(None), cx));
        cx.run_until_parked();
        let push = panel.read_with(cx, |panel, _| {
            panel.inputs.as_ref().unwrap().push_url.clone()
        });
        // Nothing changed yet.
        panel.read_with(cx, |panel, cx| assert!(!panel.can_confirm(cx)));
        push.update_in(cx, |input, window, cx| {
            input.set_value(" git@example.com:a.git ", window, cx);
        });
        panel.read_with(cx, |panel, cx| assert!(panel.can_confirm(cx)));
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(config("remote.origin.pushurl"), "git@example.com:a.git");
        assert_eq!(config("remote.origin.url"), "https://example.com/a.git");

        // Opening it again shows the push URL; clearing it pushes to the
        // URL again.
        panel.update(cx, |panel, cx| {
            panel.show(edit(Some("git@example.com:a.git")), cx);
        });
        cx.run_until_parked();
        push.read_with(cx, |input, _| {
            assert_eq!(input.value().as_ref(), "git@example.com:a.git");
        });
        push.update_in(cx, |input, window, cx| input.set_value("", window, cx));
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(config("remote.origin.pushurl"), "");
    }

    #[gpui_kit::test]
    fn previews_whether_a_merge_would_conflict(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["switch", "-qc", "clash"]);
        std::fs::write(root.join("a.txt"), "theirs\n").unwrap();
        git(root, &["commit", "-qam", "clash"]);
        git(root, &["switch", "-qc", "calm", "main"]);
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "calm"]);
        git(root, &["switch", "-q", "main"]);
        std::fs::write(root.join("a.txt"), "mine\n").unwrap();
        git(root, &["commit", "-qam", "mine"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| panel.drop_branch("clash", "main", cx));
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.merge_outlook("clash"), Some(MergeOutlook::Checking));
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            let outlook = panel.merge_outlook("clash").unwrap();
            assert_eq!(outlook, MergeOutlook::Conflicts(vec!["a.txt".into()]));
            assert_eq!(outlook.badge(false), ("1 conflict".to_owned(), true));
            let open = panel.dialog().unwrap().clone();
            assert_eq!(
                panel.integrate_note(&open),
                Some(("Conflicts in a.txt".to_owned(), true))
            );
        });
        panel.update(cx, |panel, cx| {
            panel.set_integrate_mode(IntegrateMode::Rebase, cx);
        });
        panel.read_with(cx, |panel, _| {
            let open = panel.dialog().unwrap().clone();
            assert_eq!(
                panel.integrate_note(&open),
                Some((
                    "Stops at commit 1 of 1, “mine”, for conflicts in a.txt".to_owned(),
                    true
                ))
            );
        });

        // The menu shows the preview once it lands.
        panel.update(cx, |panel, cx| {
            panel.set_ref_menu(
                "calm".into(),
                "refs/heads/calm".into(),
                |this, cx| this.integrate_items("calm", true, cx),
                cx,
            );
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.merge_outlook("calm"),
                Some(MergeOutlook::Clean { dirty: false })
            );
        });
        // An ancestor is already merged.
        panel.update(cx, |panel, cx| {
            panel.load_merge_preview("base".into(), "main~1".into(), cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            let outlook = panel.merge_outlook("base").unwrap();
            assert_eq!(outlook, MergeOutlook::AlreadyMerged);
            assert_eq!(outlook.badge(true).0, "Nothing to merge");
        });
        assert_eq!(
            file_list(&["a/x.rs".into(), "y.rs".into(), "z.rs".into(), "w.rs".into()]),
            "x.rs, y.rs and 2 more"
        );
        assert_eq!(
            file_list(&["a/mod.rs".into(), "b/mod.rs".into()]),
            "a/mod.rs and b/mod.rs"
        );
    }

    #[gpui_kit::test]
    fn merges_several_branches_and_unrelated_histories(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        for name in ["docs", "tests", "ci"] {
            git(root, &["switch", "-qc", name, "main"]);
            std::fs::write(root.join(name), name).unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-qm", name]);
        }
        git(root, &["switch", "-q", "--orphan", "imported"]);
        std::fs::write(root.join("imported"), "imported").unwrap();
        git(root, &["add", "imported"]);
        git(root, &["commit", "-qm", "imported"]);
        git(root, &["switch", "-q", "main"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            panel.merge_several(Some("tests".into()), cx);
        });
        panel.read_with(cx, |panel, cx| {
            let Some(RefDialog::MergeSeveral { candidates }) = panel.dialog() else {
                panic!("Merge Branches is open");
            };
            assert_eq!(candidates, &["ci", "docs", "imported", "tests"]);
            assert_eq!(panel.merge_chosen, ["tests"]);
            assert!(panel.can_confirm(cx));
        });
        panel.update(cx, |panel, cx| {
            panel.choose_for_merge("tests", false, cx);
        });
        panel.read_with(cx, |panel, cx| assert!(!panel.can_confirm(cx)));
        panel.update(cx, |panel, cx| {
            panel.choose_for_merge("tests", true, cx);
            panel.choose_for_merge("ci", true, cx);
            panel.choose_for_merge("docs", true, cx);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert!(
            ["ci", "docs", "tests"]
                .iter()
                .all(|f| root.join(f).exists())
        );
        let parents = std::process::Command::new("git")
            .args(["show", "-s", "--format=%P", "HEAD"])
            .current_dir(root)
            .output()
            .unwrap();
        // main had nothing of its own, so Git fast-forwards to the first
        // and merges the other two.
        assert_eq!(
            String::from_utf8_lossy(&parents.stdout)
                .split_whitespace()
                .count(),
            3
        );

        // An unrelated history is refused, then joined on Merge Anyway.
        panel.update(cx, |panel, cx| panel.merge("imported".into(), cx));
        cx.run_until_parked();
        assert!(!root.join("imported").exists());
        panel.read_with(cx, |panel, _| assert!(panel.can_merge_anyway()));
        panel.update(cx, RefsPanel::merge_anyway);
        cx.run_until_parked();
        assert!(root.join("imported").exists());
        panel.read_with(cx, |panel, _| assert!(!panel.can_merge_anyway()));
    }

    #[gpui_kit::test]
    fn describes_a_branch_and_edits_its_description(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        git(
            root,
            &[
                "-c",
                "user.name=A",
                "-c",
                "user.email=a@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        let describe = |text: &str, cx: &mut gpui_kit::VisualTestContext| {
            panel.update(cx, |panel, cx| {
                panel.show(
                    RefDialog::DescribeBranch {
                        name: "main".into(),
                    },
                    cx,
                );
            });
            cx.run_until_parked();
            let message = panel.read_with(cx, |panel, _| {
                panel.inputs.as_ref().unwrap().message.clone()
            });
            let shown = message.read_with(cx, |input, _| input.value().to_string());
            message.update_in(cx, |input, window, cx| input.set_value(text, window, cx));
            panel.update_in(cx, RefsPanel::confirm);
            cx.run_until_parked();
            shown
        };
        let description = |cx: &mut gpui_kit::VisualTestContext| {
            model.read_with(cx, |model, _| {
                model.snapshot().unwrap().descriptions.get("main").cloned()
            })
        };

        assert_eq!(describe("Release line", cx), "");
        assert_eq!(description(cx).as_deref(), Some("Release line"));
        // Editing starts from the description, and clearing it removes it.
        assert_eq!(describe("", cx), "Release line");
        assert_eq!(description(cx), None);
    }

    #[gpui_kit::test]
    fn stashes_only_the_chosen_files(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        std::fs::write(root.join("b.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        std::fs::write(root.join("a.txt"), "2").unwrap();
        std::fs::write(root.join("b.txt"), "2").unwrap();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.show_stash_files(vec![PathBuf::from("a.txt")], cx);
            assert_eq!(panel.stash_paths(), [PathBuf::from("a.txt")]);
        });
        cx.run_until_parked();
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "2");
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().stashes.len(), 1);
        });
    }

    #[gpui_kit::test]
    fn fast_forwards_another_branch_in_place(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["branch", "--track", "old", "main"]);
        std::fs::write(root.join("a.txt"), "2").unwrap();
        git(root, &["commit", "-qam", "second"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            let snapshot = model.snapshot().unwrap();
            let old = snapshot.branches.iter().find(|b| b.name == "old").unwrap();
            assert_eq!(old.upstream.as_ref().unwrap().behind, 1);
        });
        panel.update(cx, |panel, cx| panel.fast_forward("old".into(), cx));
        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            let snapshot = model.snapshot().unwrap();
            let old = snapshot.branches.iter().find(|b| b.name == "old").unwrap();
            let main = snapshot.branches.iter().find(|b| b.name == "main").unwrap();
            assert_eq!(old.oid, main.oid);
            assert!(main.is_head);
        });
    }

    #[gpui_kit::test]
    fn stashes_only_staged_changes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        std::fs::write(root.join("b.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        std::fs::write(root.join("b.txt"), "2").unwrap();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        // Nothing staged: not offered.
        panel.read_with(cx, |panel, cx| assert!(!panel.only_staged_offered(cx)));

        std::fs::write(root.join("a.txt"), "2").unwrap();
        git(root, &["add", "a.txt"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| assert!(panel.only_staged_offered(cx)));
        panel.update(cx, |panel, cx| {
            panel.show(RefDialog::StashChanges, cx);
            panel.stash_options.only_staged = true;
        });
        cx.run_until_parked();
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "2");
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().stashes.len(), 1);
        });
        // The next stash starts over, and a stash of chosen files never
        // offers it.
        panel.update(cx, |panel, cx| {
            panel.show_stash_files(vec!["b.txt".into()], cx);
            assert!(!panel.stash_options.only_staged);
            assert!(!panel.only_staged_offered(cx));
        });
    }

    #[gpui_kit::test]
    fn stashes_save_view_pop_and_drop(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        std::fs::write(root.join("a.txt"), "2").unwrap();
        std::fs::write(root.join("new.txt"), "new").unwrap();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        let stashes = |cx: &mut gpui_kit::VisualTestContext| {
            model.read_with(cx, |model, _| model.snapshot().unwrap().stashes.clone())
        };

        panel.update(cx, |panel, cx| panel.show(RefDialog::StashChanges, cx));
        cx.run_until_parked();
        let input = panel.read_with(cx, |panel, _| {
            panel.inputs.as_ref().unwrap().stash_message.clone()
        });
        input.update_in(cx, |input, window, cx| {
            input.set_value("halfway", window, cx);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        let saved = stashes(cx);
        assert_eq!(saved.len(), 1);
        assert!(saved[0].message.contains("halfway"));
        // Untracked files go with it by default.
        assert!(!root.join("new.txt").exists());

        let shown = Arc::new(Mutex::new(None));
        let _events = cx.update(|_, cx| {
            let shown = shown.clone();
            cx.subscribe(&panel, move |_, event: &RefsEvent, _| {
                *shown.lock().unwrap() = Some(event.clone());
            })
        });
        panel.update(cx, |panel, cx| panel.view_stash(&saved[0], cx));
        assert!(matches!(
            shown.lock().unwrap().as_ref(),
            Some(RefsEvent::ShowDiff(DiffTarget::Range { .. }, _))
        ));

        panel.update(cx, |panel, cx| panel.apply_stash(&saved[0], true, cx));
        cx.run_until_parked();
        assert_eq!(stashes(cx), [] as [bonsai_git::Stash; 0]);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "2");
        assert!(root.join("new.txt").exists());

        // Dropping asks first and then deletes the stash.
        git(root, &["stash", "push", "-qm", "again"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        let again = stashes(cx)[0].clone();
        panel.update(cx, |panel, cx| {
            let items = panel.stash_menu(&again, cx);
            assert_eq!(items.len(), 8);
            panel.show(
                RefDialog::DropStash {
                    index: again.index,
                    oid: again.oid.clone(),
                    message: again.message.clone(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(stashes(cx), [] as [bonsai_git::Stash; 0]);

        // A stash made on an older commit becomes a branch there, applied
        // even though the file has moved on since.
        let out = |args: &[&str]| {
            let g = Git::locate(None).unwrap();
            g.run(&g.command(args.iter().copied()).cwd(root))
                .unwrap()
                .stdout_lossy()
                .trim()
                .to_owned()
        };
        let base = out(&["rev-parse", "HEAD"]);
        std::fs::write(root.join("a.txt"), "stashed").unwrap();
        git(root, &["stash", "push", "-qm", "old idea"]);
        std::fs::write(root.join("a.txt"), "moved on").unwrap();
        git(root, &["commit", "-qam", "moved on"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        let old = stashes(cx)[0].clone();
        panel.update(cx, |panel, cx| {
            panel.show(
                RefDialog::StashBranch {
                    index: old.index,
                    oid: old.oid.clone(),
                    message: old.message.clone(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        let name = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().name.clone());
        name.update_in(cx, |input, window, cx| {
            input.set_value("old-idea", window, cx);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(out(&["branch", "--show-current"]), "old-idea");
        assert_eq!(out(&["rev-parse", "HEAD"]), base);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "stashed"
        );
        assert_eq!(stashes(cx), [] as [bonsai_git::Stash; 0]);
    }

    #[gpui_kit::test]
    fn adds_opens_and_removes_worktrees(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        // Git reports real paths (macOS temp folders are behind a symlink).
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("orchard");
        std::fs::create_dir(&root).unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "1").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "base"]);
        git(&root, &["branch", "feature/login"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let _events = cx.update(|_, cx| {
            let opened = opened.clone();
            cx.subscribe(&panel, move |_, event: &RefsEvent, _| {
                if let RefsEvent::OpenRepository(path) = event {
                    opened.lock().unwrap().push(path.clone());
                }
            })
        });

        // An existing branch, into the default sibling folder.
        panel.update(cx, |panel, cx| {
            panel.show(
                RefDialog::AddWorktree {
                    branch: Some("feature/login".into()),
                },
                cx,
            );
        });
        cx.run_until_parked();
        let expected = base.join("orchard-feature-login");
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.worktree_folder(cx), expected);
            assert!(panel.can_confirm(cx));
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(
            opened.lock().unwrap().as_slice(),
            std::slice::from_ref(&expected)
        );
        assert_eq!(
            std::fs::read_to_string(expected.join("a.txt")).unwrap(),
            "1"
        );

        // `main` is checked out here and `feature/login` there now.
        panel.update(cx, |panel, cx| {
            panel.show(RefDialog::AddWorktree { branch: None }, cx);
        });
        cx.run_until_parked();
        let name = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().name.clone());
        for taken in ["main", "feature/login"] {
            name.update_in(cx, |input, window, cx| input.set_value(taken, window, cx));
            panel.read_with(cx, |panel, cx| {
                assert!(!panel.can_confirm(cx));
                assert!(panel.worktree_problem(cx).unwrap().contains("checked out"));
            });
        }
        // A new name makes a branch, in the folder typed.
        name.update_in(cx, |input, window, cx| input.set_value("spike", window, cx));
        let folder = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().folder.clone());
        let typed = base.join("elsewhere");
        folder.update_in(cx, |input, window, cx| {
            input.set_value(typed.to_string_lossy().into_owned(), window, cx);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(opened.lock().unwrap().last(), Some(&typed));
        model.read_with(cx, |model, _| {
            let snapshot = model.snapshot().unwrap();
            let branches: Vec<_> = snapshot
                .worktrees
                .iter()
                .map(|w| w.branch.clone())
                .collect();
            assert_eq!(snapshot.worktrees.len(), 3, "{branches:?}");
            assert!(snapshot.branches.iter().any(|b| b.name == "spike"));
        });

        // A branch checked out elsewhere opens its worktree instead of switching.
        panel.read_with(cx, |panel, cx| {
            let snapshot = panel.snapshot(cx).unwrap();
            let elsewhere = panel.worktree_of("feature/login", snapshot).unwrap();
            assert_eq!(canonical(&elsewhere.path), canonical(&expected));
            assert!(panel.worktree_of("main", snapshot).is_none());
        });

        // Removing one with changes asks before forcing.
        std::fs::write(expected.join("a.txt"), "edited").unwrap();
        panel.update(cx, |panel, cx| {
            panel.remove_worktree(expected.clone(), false, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.dialog(),
                Some(&RefDialog::RemoveWorktree {
                    path: expected.clone(),
                    dirty: true,
                })
            );
        });
        assert!(expected.exists());
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert!(!expected.exists());
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().worktrees.len(), 2);
        });
    }

    #[test]
    fn names_a_submodule_folder_after_its_repository() {
        assert_eq!(submodule_folder("https://example.com/team/lib.git"), "lib");
        assert_eq!(
            submodule_folder("git@example.com:team/vendor-lib.git"),
            "vendor-lib"
        );
        assert_eq!(submodule_folder("../shared/"), "shared");
    }

    #[gpui_kit::test]
    fn checks_an_annotated_tag(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let g = Git::locate(None).unwrap();
        let repository = Repository::init(&g, &root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        git(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&root, &["tag", "-a", "v1", "-m", "First release"]);
        git(&root, &["tag", "light"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            let snapshot = panel.snapshot(cx).unwrap().clone();
            // Only annotated tags have something to check.
            assert_eq!(
                panel.tag_menu("v1", &snapshot, cx).len(),
                panel.tag_menu("light", &snapshot, cx).len() + 1
            );
            panel.show(RefDialog::CheckTag { name: "v1".into() }, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            let check = panel.tag_check.clone().unwrap().unwrap();
            assert_eq!(check.message, "First release");
            assert_eq!(
                check.signature.status,
                bonsai_git::SignatureStatus::Unsigned
            );
            assert!(panel.can_confirm(cx));
        });
    }

    #[gpui_kit::test]
    fn lists_what_copy_everything_pushes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("work");
        let new = dir.path().canonicalize().unwrap().join("new.git");
        let g = Git::locate(None).unwrap();
        let repository = Repository::init(&g, &root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        git(&root, &["commit", "-q", "--allow-empty", "-m", "One"]);
        git(&root, &["tag", "v1"]);
        git(&root, &["init", "-q", "--bare", new.to_str().unwrap()]);
        git(&root, &["remote", "add", "new", new.to_str().unwrap()]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            panel.show(
                RefDialog::CopyToRemote {
                    target: "new".into(),
                    from: None,
                },
                cx,
            );
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            let plan = panel.copy_plan.clone().unwrap().unwrap();
            assert_eq!((plan.branch_count(), plan.tags.len()), (1, 1));
            assert!(
                copy_description("new", None, &plan)
                    .starts_with("Pushes 1 branch and 1 tag to new")
            );
            assert!(panel.can_confirm(cx));
            panel.set_copy_choice(true, false, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.copy_plan.clone().unwrap().unwrap().tags.len(), 0);
        });
    }

    #[gpui_kit::test]
    fn joins_a_first_commit_to_an_earlier_history(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let g = Git::locate(None).unwrap();
        let repository = Repository::init(&g, &root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        git(&root, &["switch", "-q", "--orphan", "old"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "Old"]);
        git(&root, &["switch", "-q", "--orphan", "main"]);
        git(
            &root,
            &["commit", "-q", "--allow-empty", "-m", "Fresh start"],
        );
        let first = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&root)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            panel.show(
                RefDialog::JoinHistories {
                    root: first.clone(),
                    earlier: "refs/heads/old".into(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            let plan = panel.join_plan.clone().unwrap().unwrap();
            assert_eq!(plan.branches, ["main"]);
            assert!(join_description("old", &plan).contains("The first commit of main gets old"));
            assert!(panel.can_confirm(cx));
        });
    }

    #[gpui_kit::test]
    fn creates_a_branch_with_no_history(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let g = Git::locate(None).unwrap();
        let repository = Repository::init(&g, &root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(&root, &["config", key, value]);
        }
        std::fs::write(root.join("a.txt"), "a").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "base"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        for (name, history, files) in [
            ("pages", NewHistory::Empty, ""),
            ("fresh", NewHistory::KeepFiles, "a.txt\n"),
        ] {
            git(&root, &["switch", "-q", "main"]);
            panel.update(cx, |panel, cx| {
                panel.show(RefDialog::CreateBranch { start: None }, cx);
                assert_eq!(panel.new_history, NewHistory::Continue);
                panel.new_history = history;
            });
            cx.run_until_parked();
            let input = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().name.clone());
            input.update_in(cx, |input, window, cx| input.set_value(name, window, cx));
            panel.update_in(cx, RefsPanel::confirm);
            cx.run_until_parked();
            let out = |args: &[&str]| {
                g.run_unchecked(&g.command(args.iter().copied()).cwd(&root))
                    .unwrap()
                    .stdout_lossy()
            };
            assert_eq!(out(&["branch", "--show-current"]).trim(), name);
            assert_eq!(out(&["ls-files"]), files);
            assert_eq!(out(&["rev-parse", "--verify", "-q", "HEAD"]), "");
        }
    }

    #[gpui_kit::test]
    fn adds_and_pulls_a_subtree(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let g = Git::locate(None).unwrap();
        let mut repositories = Vec::new();
        for name in ["kit", "app"] {
            let root = base.join(name);
            std::fs::create_dir(&root).unwrap();
            repositories.push(Repository::init(&g, &root, Some("main")).unwrap());
            for (key, value) in [
                ("user.name", "Ada Lovelace"),
                ("user.email", "ada@example.com"),
                ("commit.gpgsign", "false"),
            ] {
                git(&root, &["config", key, value]);
            }
            std::fs::write(root.join(format!("{name}.txt")), name).unwrap();
            git(&root, &["add", "."]);
            git(&root, &["commit", "-qm", "base"]);
        }
        let (app, kit) = (base.join("app"), base.join("kit"));
        let repository = repositories.pop().unwrap();
        if !repository.has_subtree() {
            return;
        }
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| panel.show(RefDialog::Subtrees, cx));
        cx.run_until_parked();
        let (repository, branch) = panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.subtrees, Some(Ok(Vec::new())));
            assert!(!panel.can_confirm(cx));
            let inputs = panel.inputs.as_ref().unwrap();
            (
                inputs.subtree_repository.clone(),
                inputs.subtree_branch.clone(),
            )
        });
        repository.update_in(cx, |input, window, cx| {
            input.set_value(kit.to_string_lossy().into_owned(), window, cx);
        });
        branch.update_in(cx, |input, window, cx| input.set_value("main", window, cx));
        panel.read_with(cx, |panel, cx| {
            // The folder defaults to the repository's name.
            assert_eq!(panel.subtree_fields(cx).2, "kit");
            assert!(panel.can_confirm(cx));
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(app.join("kit/kit.txt")).unwrap(),
            "kit"
        );

        // It's listed next time, and picking it sets up a pull.
        std::fs::write(kit.join("kit.txt"), "kit 2").unwrap();
        git(&kit, &["commit", "-qam", "Two"]);
        panel.update(cx, |panel, cx| panel.show(RefDialog::Subtrees, cx));
        cx.run_until_parked();
        let found = panel.read_with(cx, |panel, _| match &panel.subtrees {
            Some(Ok(found)) => found.clone(),
            other => panic!("{other:?}"),
        });
        assert_eq!(found.len(), 1);
        panel.update_in(cx, |panel, window, cx| {
            panel.pick_subtree(&found[0], window, cx);
        });
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.subtree.action, bonsai_git::SubtreeAction::Pull);
            assert!(panel.can_confirm(cx));
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(app.join("kit/kit.txt")).unwrap(),
            "kit 2"
        );
    }

    #[gpui_kit::test]
    fn adds_and_removes_submodules(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        // Submodules from a local folder need this since Git 2.38.
        let g = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_COUNT", "1")
            .with_env("GIT_CONFIG_KEY_0", "protocol.file.allow")
            .with_env("GIT_CONFIG_VALUE_0", "always");
        let mut repositories = Vec::new();
        for name in ["library", "app"] {
            let root = base.join(name);
            std::fs::create_dir(&root).unwrap();
            repositories.push(Repository::init(&g, &root, Some("main")).unwrap());
            for (key, value) in [
                ("user.name", "Ada Lovelace"),
                ("user.email", "ada@example.com"),
                ("commit.gpgsign", "false"),
            ] {
                git(&root, &["config", key, value]);
            }
            std::fs::write(root.join("a.txt"), name).unwrap();
            git(&root, &["add", "."]);
            git(&root, &["commit", "-qm", "base"]);
        }
        let app = base.join("app");
        let repository = repositories.pop().unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (panel, cx) = cx.add_window_view(|_, cx| RefsPanel::new(model.clone(), cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| panel.show(RefDialog::AddSubmodule, cx));
        cx.run_until_parked();
        let url = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().url.clone());
        panel.read_with(cx, |panel, cx| assert!(!panel.can_confirm(cx)));
        url.update_in(cx, |input, window, cx| {
            input.set_value(
                base.join("library").to_string_lossy().into_owned(),
                window,
                cx,
            );
        });
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.submodule_path(cx), PathBuf::from("library"));
            assert!(panel.can_confirm(cx));
        });
        let folder = panel.read_with(cx, |panel, _| panel.inputs.as_ref().unwrap().folder.clone());
        folder.update_in(cx, |input, window, cx| {
            input.set_value("vendor/lib", window, cx);
        });
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            let submodules = &model.snapshot().unwrap().submodules;
            assert_eq!(submodules.len(), 1);
            assert_eq!(submodules[0].path, PathBuf::from("vendor/lib"));
            assert_eq!(submodules[0].state, SubmoduleState::UpToDate);
        });
        assert!(app.join("vendor/lib/a.txt").exists());

        panel.update(cx, |panel, cx| {
            panel.show(
                RefDialog::RemoveSubmodule {
                    path: "vendor/lib".into(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, RefsPanel::confirm);
        cx.run_until_parked();
        assert!(!app.join("vendor/lib").exists());
    }
}

#[cfg(test)]
mod rebase_note_tests {
    use bonsai_git::{BranchCommit, CopyCheck, Oid, RebasePreview, Replay};

    use super::{reapply_by_default, rebase_note};

    fn commit(summary: &str, check: CopyCheck) -> BranchCommit {
        BranchCommit {
            oid: Oid::new("0".repeat(40)),
            summary: summary.to_owned(),
            check,
        }
    }

    #[test]
    fn counts_what_a_rebase_leaves_out_and_drops() {
        let preview = RebasePreview {
            behind: 2,
            ahead: 5,
            copies: vec![
                commit("x", CopyCheck::Same),
                commit("y", CopyCheck::Changes),
            ],
            plain: Replay {
                commits: 3,
                emptied: vec![commit("z", CopyCheck::Unchecked)],
                complete: true,
                stop: None,
            },
            with_copies: Some(Replay {
                commits: 5,
                emptied: vec![
                    commit("x", CopyCheck::Unchecked),
                    commit("z", CopyCheck::Unchecked),
                ],
                complete: true,
                stop: None,
            }),
            ..RebasePreview::default()
        };
        assert_eq!(
            rebase_note(&preview, "main", false),
            Some((
                "Replays 2 commits without conflicts, leaves out 2 that main already has and drops 1 that main undid or changed"
                    .to_owned(),
                true
            ))
        );
        assert_eq!(
            rebase_note(&preview, "main", true),
            Some((
                "Replays 3 commits without conflicts and leaves out 2 that main already has"
                    .to_owned(),
                false
            ))
        );
        // Every commit a copy, the only one main undid.
        let undone = RebasePreview {
            behind: 1,
            ahead: 1,
            copies: vec![commit("y", CopyCheck::Changes)],
            plain: Replay {
                complete: true,
                ..Replay::default()
            },
            with_copies: Some(Replay {
                commits: 1,
                complete: true,
                ..Replay::default()
            }),
            ..RebasePreview::default()
        };
        assert_eq!(
            rebase_note(&undone, "main", false).map(|(note, _)| note),
            Some("Replays nothing and drops 1 that main undid or changed".to_owned())
        );
        assert_eq!(
            rebase_note(&undone, "main", true).map(|(note, _)| note),
            Some("Replays 1 commit without conflicts".to_owned())
        );
    }

    #[test]
    fn replays_copies_unless_one_stops_for_conflicts() {
        let stop = |summary: &str| bonsai_git::RebaseStop {
            position: 1,
            oid: Oid::new(summary.repeat(40)),
            summary: summary.to_owned(),
            files: vec!["a".to_owned()],
        };
        let copy = |summary: &str, check| BranchCommit {
            oid: Oid::new(summary.repeat(40)),
            summary: summary.to_owned(),
            check,
        };
        let preview =
            |copies: Vec<BranchCommit>, stop: Option<bonsai_git::RebaseStop>| RebasePreview {
                copies,
                with_copies: Some(Replay {
                    stop,
                    ..Replay::default()
                }),
                ..RebasePreview::default()
            };
        // Changed and clean in order.
        assert!(reapply_by_default(&preview(
            vec![copy("a", CopyCheck::Changes)],
            None
        )));
        // Conflicts alone, but clean in order.
        assert!(reapply_by_default(&preview(
            vec![copy("a", CopyCheck::Conflicts)],
            None
        )));
        // Stops at the copy: a plain rebase is left alone.
        assert!(!reapply_by_default(&preview(
            vec![copy("a", CopyCheck::Conflicts)],
            Some(stop("a"))
        )));
        // Stops at the branch's own commit, which a plain rebase may too.
        assert!(reapply_by_default(&preview(
            vec![copy("a", CopyCheck::Changes)],
            Some(stop("b"))
        )));
        // Nothing to replay them for.
        assert!(!reapply_by_default(&RebasePreview::default()));
    }
}
