//! Pull requests and issues of the repository's hosted remote
//! (CONTEXT.md: Pull request): a list beside the sidebar, filtered by state and
//! paged, and a detail pane with the description, Open in Browser and, for
//! pull requests, Check Out.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use bonsai_git::{CodeOwners, MergePreview, NewWorktree, Snapshot};
use bonsai_keychain::{Secret, TokenStore};
use bonsai_providers::{
    ChangedFile, Check, CheckState, DraftComment, FileChange, HttpClient, Issue, ItemEdit,
    ItemKind, ItemState, Label, LineComment, LineTarget, MergeMethod, Milestone, Person, Provider,
    ProviderKind, PullCommit, PullRequest, Reviewer, ReviewerStatus, StateFilter, TimelineEvent,
    Verdict, hosted_repository,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, Connected, account_provider},
    pending_comments::{HeldComment, Unsent},
    repository::{RepositoryEvent, RepositoryModel},
    review_progress::{HostMark, ReviewProgress},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        checkbox::Checkbox,
        composer::ComposerState,
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        tag::Tag,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

mod attachments;
mod composer;
mod conversation;
mod detail;
mod display;
mod fresh;
mod lines;
mod links;
mod list;
mod merge_blockers;
mod merge_options;
mod reviewers;
mod search;
mod unsent;

pub use conversation::{Conversation, count_reaction};
pub(crate) use conversation::{Entry, timeline};
pub use detail::DetailSection;
pub(crate) use display::label_color;
pub use display::{due_text, parse_time, pull_state_color, pull_state_icon, pull_state_label};
pub use lines::{SuggestedChange, line_numbers, line_text, range_target};
pub use links::{closing_issues, link_references, link_work_items, reference_in};
pub use list::{Involves, matches_query};
pub use merge_options::{MergeMessage, MergedHere};
pub use search::SearchStatus;

use composer::{SavedReplies, reply_items};
use conversation::CommentState;
use display::{label_color_for, when};
use lines::{
    FileFacts, PATCH_LINES, capitalize, comment_lines_text, draft_note, line_numbers_iter,
    split_suggestion, suggested_change, target_lines_text,
};
use links::WORK_ITEMS;
use list::ListCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedKind {
    PullRequests,
    Issues,
}

impl HostedKind {
    fn noun(self) -> &'static str {
        match self {
            Self::PullRequests => "pull requests",
            Self::Issues => "issues",
        }
    }
}

/// Where accounts and tokens come from, and how requests go out.
#[derive(Clone)]
pub struct HostedEnv {
    pub accounts_path: PathBuf,
    pub store: Arc<dyn TokenStore>,
    pub client: Arc<dyn HttpClient>,
}

pub enum HostedEvent {
    ManageAccounts,
    CreatePullRequest,
    CreateIssue,
    /// Open this folder (a worktree a pull request was checked out in) in
    /// a tab.
    OpenRepository(PathBuf),
    /// Select this commit, which is in the local repository, in History.
    ShowCommit(String),
    /// Show this issue of the same repository in Issues.
    ShowIssue(u64),
    /// Show `#number` from a comment: in whichever list holds it, or on
    /// the host. `pull` is set when the reference names a merge request
    /// (GitLab's `!number`).
    ShowReference {
        number: u64,
        pull: bool,
    },
    /// Open Compare with `head` against `base`, commits in the local
    /// repository.
    Compare {
        base: String,
        head: String,
    },
    /// Open Compare with what changed on pull request `number` since your
    /// last review of it, `base`.
    CompareSinceReview {
        number: u64,
        base: String,
        head: String,
        reviewed_at: Option<SystemTime>,
    },
    /// Open Clean Up Branches, after switching away from a branch that
    /// merged.
    CleanUpBranches,
}

/// A merged pull request's branch still on the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftoverBranch {
    pub remote: String,
    pub branch: String,
    /// Whether the local branch of the same name is deleted too.
    pub local: bool,
}

/// The remote whose pull requests and issues are shown, and the account
/// that reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub remote: String,
    pub host: String,
    pub full_name: String,
    pub connected: Connected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Availability {
    /// No remote on a host Bonsai knows how to read.
    NoRemote,
    /// A hosted remote, but no account on its host.
    NoAccount(String),
    Ready(Target),
}

/// The remote to read: `origin` first, then the others in order, the first
/// with an account on its host.
fn availability(snapshot: Option<&Snapshot>, accounts: &[Connected]) -> Availability {
    let Some(snapshot) = snapshot else {
        return Availability::NoRemote;
    };
    let mut remotes: Vec<_> = snapshot.remotes.iter().collect();
    remotes.sort_by_key(|r| r.name != "origin");
    let mut first_host = None;
    for remote in remotes {
        let Some(url) = remote.fetch_url.as_deref() else {
            continue;
        };
        // A remote on a connected Azure DevOps Server, in that account's
        // collection: its host alone doesn't say it is one.
        if let Some((connected, full_name)) = accounts.iter().find_map(|c| {
            (c.account.kind == ProviderKind::AzureDevOps)
                .then(|| bonsai_providers::azure::Instance::parse(&c.account.api_url))
                .flatten()
                .and_then(|instance| instance.repository(url))
                .map(|full_name| (c, full_name))
        }) {
            return Availability::Ready(Target {
                remote: remote.name.clone(),
                host: connected.account.host.clone(),
                full_name,
                connected: connected.clone(),
            });
        }
        let Some((host, full_name)) = hosted_repository(url) else {
            continue;
        };
        // An Azure DevOps Server account reads only its collection's
        // remotes, found above.
        let on_host = |c: &&Connected| {
            c.account.host.eq_ignore_ascii_case(&host)
                && (c.account.kind != ProviderKind::AzureDevOps
                    || c.account.host == bonsai_providers::azure::HOST)
        };
        // Azure DevOps accounts share one host: prefer the remote's
        // organization.
        let org = full_name.split('/').next().unwrap_or_default();
        if let Some(connected) = accounts
            .iter()
            .filter(on_host)
            .find(|c| {
                c.account.kind == ProviderKind::AzureDevOps
                    && bonsai_providers::azure::collection(&c.account.api_url)
                        .is_some_and(|o| o.eq_ignore_ascii_case(org))
            })
            .or_else(|| accounts.iter().find(on_host))
        {
            return Availability::Ready(Target {
                remote: remote.name.clone(),
                host,
                full_name,
                connected: connected.clone(),
            });
        }
        first_host.get_or_insert(host);
    }
    first_host.map_or(Availability::NoRemote, Availability::NoAccount)
}

/// The hosted repository, its API credential and its provider, for reading
/// things like a commit's checks; `None` without a hosted remote and an
/// account on its host.
#[must_use]
pub fn read_session(
    snapshot: Option<&Snapshot>,
    env: &HostedEnv,
) -> Option<(String, String, Box<dyn Provider>)> {
    let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
    let Availability::Ready(target) = availability(snapshot, accounts.list()) else {
        return None;
    };
    let token = match accounts.token(&target.connected) {
        Some(token) => token,
        None if crate::http::replaying() => Secret::new(""),
        None => return None,
    };
    let api = target.connected.api_token(&token);
    let provider = account_provider(&target.connected.account, env.client.clone());
    Some((target.full_name, api, provider))
}

/// The account [`read_session`] reads with, as the Inbox names it
/// (`host/user`).
#[must_use]
pub fn read_account(snapshot: Option<&Snapshot>, env: &HostedEnv) -> Option<String> {
    let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
    match availability(snapshot, accounts.list()) {
        Availability::Ready(target) => Some(crate::global_inbox::feed_key(&target.connected)),
        _ => None,
    }
}

/// Whether the repository has a remote on a host Bonsai reads, with an
/// account for it or not.
#[must_use]
pub fn has_hosted_remote(snapshot: Option<&Snapshot>) -> bool {
    availability(snapshot, &[]) != Availability::NoRemote
}

/// Whether the repository has a hosted remote and an account on its host,
/// so pull requests can be opened for it.
#[must_use]
pub fn has_hosted_account(snapshot: Option<&Snapshot>, env: &HostedEnv) -> bool {
    let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
    matches!(
        availability(snapshot, accounts.list()),
        Availability::Ready(_)
    )
}

/// The host of this repository's hosted remote when no account is
/// connected for it, such as `github.com`: the pages that read the host
/// have nothing to show until one is.
#[must_use]
pub fn account_needed(snapshot: Option<&Snapshot>, accounts: &[Connected]) -> Option<String> {
    match availability(snapshot, accounts) {
        Availability::NoAccount(host) => Some(host),
        _ => None,
    }
}

/// A hosting service's display name.
#[must_use]
pub fn service_name(host: &str) -> String {
    host_name(host)
}

/// Where a release of this repository goes: the hosted remote with an
/// account, or why there is none.
pub fn release_target(
    snapshot: Option<&Snapshot>,
    accounts: &[Connected],
) -> Result<Target, SharedString> {
    match availability(snapshot, accounts) {
        Availability::Ready(target)
            if target.connected.account.kind == bonsai_providers::ProviderKind::Bitbucket =>
        {
            Err("Bitbucket has no releases. Tags you push show on its Tags page.".into())
        }
        Availability::Ready(target) => Ok(target),
        Availability::NoAccount(host) => Err(format!(
            "Connect your {host} account in Accounts to publish releases there."
        )
        .into()),
        Availability::NoRemote => Err(
            "This repository has no remote on GitHub, GitLab or Gitea to publish a release on."
                .into(),
        ),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullInfo {
    pub head: String,
    pub head_fork: Option<String>,
    pub head_sha: Option<String>,
    pub base: String,
    /// Whether the host will merge it once its checks pass.
    pub auto_merge: bool,
    /// People and teams asked to review it who haven't yet.
    pub reviewers: Vec<Reviewer>,
}

/// A pull request or an issue, as the list and detail show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author: Person,
    pub state: ItemState,
    pub labels: Vec<Label>,
    /// Usernames it is assigned to.
    pub assignees: Vec<String>,
    pub milestone: Option<Milestone>,
    pub comments: Option<u32>,
    pub created_at: String,
    pub updated_at: String,
    pub web_url: String,
    pub pull: Option<PullInfo>,
    /// An issue closed as not planned rather than done.
    pub not_planned: bool,
    /// See [`Issue::kinds`].
    pub kinds: Vec<String>,
}

impl From<PullRequest> for Item {
    fn from(p: PullRequest) -> Self {
        Self {
            number: p.number,
            title: p.title,
            body: p.body,
            author: p.author,
            state: p.state,
            labels: p.labels,
            assignees: p.assignees,
            milestone: p.milestone,
            comments: p.comments,
            created_at: p.created_at,
            updated_at: p.updated_at,
            web_url: p.web_url,
            pull: Some(PullInfo {
                head: p.head,
                head_fork: p.head_fork,
                head_sha: p.head_sha,
                base: p.base,
                auto_merge: p.auto_merge,
                reviewers: p.reviewers,
            }),
            not_planned: false,
            kinds: Vec::new(),
        }
    }
}

impl From<Issue> for Item {
    fn from(i: Issue) -> Self {
        Self {
            number: i.number,
            title: i.title,
            body: i.body,
            author: i.author,
            state: i.state,
            labels: i.labels,
            assignees: i.assignees,
            milestone: i.milestone,
            comments: i.comments,
            created_at: i.created_at,
            updated_at: i.updated_at,
            web_url: i.web_url,
            pull: None,
            not_planned: i.not_planned,
            kinds: i.kinds,
        }
    }
}

/// Forking the repository into the account.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ForkState {
    Idle,
    Forking,
    /// Whether it worked, and the fork and its remote or why it failed.
    Done(bool, SharedString),
}

pub struct HostedView {
    kind: HostedKind,
    env: HostedEnv,
    model: Entity<RepositoryModel>,
    availability: Availability,
    filter: StateFilter,
    involves: Involves,
    /// Words the loaded items must match, from the search field.
    query: String,
    /// Built on first render, which has the window an input needs.
    search: Option<Entity<InputState>>,
    /// The search field's placeholder, which names the filters this host
    /// has.
    search_hint: &'static str,
    /// Change these only where [`Self::relist`] follows.
    items: Vec<Item>,
    /// What the list shows of `items`: see [`ListCache`].
    list: ListCache,
    next: Option<String>,
    loading: bool,
    /// An item asked for by number that the list didn't hold yet.
    seeking: Option<u64>,
    error: Option<SharedString>,
    selected: Option<u64>,
    /// Ignores results from a request that has since been replaced.
    generation: u64,
    started: bool,
    /// Each item's comments, by number, loaded when it is first shown.
    conversations: std::collections::HashMap<u64, Conversation>,
    /// Each item's events besides comments, by number, with the item's
    /// `updated_at` when they were read so a newer item reads them again.
    /// `None` while loading; a host that fails to give them gives none.
    events: std::collections::HashMap<u64, (String, Option<Vec<TimelineEvent>>)>,
    /// The work tree's `CODEOWNERS` rules, read once for the repository
    /// when a pull request is first shown, and again on Reload.
    code_owners: Option<CodeOwners>,
    /// Counts the times `code_owners` was let go (another repository,
    /// Reload), so only the newest read lands.
    code_owners_reads: u64,
    /// The count `code_owners` was read, or is being read, for.
    code_owners_for: Option<u64>,
    /// Counts clicks on a pull request's commits, so only the newest one
    /// opens, and only while its pull request's commits are still shown.
    opening_commit: u64,
    /// Each pull request's CI checks, by number, loaded with its comments.
    checks: std::collections::HashMap<u64, Checks>,
    /// Reads the selected pull request's checks again while some run.
    checks_poll: Option<Task<()>>,
    /// What each open pull request's host says stands between it and its
    /// merge, by number, asked each time it is selected.
    readiness: std::collections::HashMap<u64, merge_blockers::Readiness>,
    /// Asks again about the selected pull request's merge after something
    /// here may have changed it; replaced, so a burst asks once.
    readiness_refresh: Option<Task<()>>,
    /// The pull request whose failed checks are being started again.
    rerunning: Option<u64>,
    /// Each pull request's changed files, loaded when Files is first shown.
    files: std::collections::HashMap<u64, Files>,
    /// What the Files tab shows of each loaded file, by pull request, in
    /// the order of `files`.
    file_facts: std::collections::HashMap<u64, Vec<FileFacts>>,
    /// Each pull request's line comments, loaded with its files.
    line_comments: std::collections::HashMap<u64, Vec<LineComment>>,
    /// The editor for a new line comment, and the line it is for.
    line_composer: Option<Entity<TextareaState>>,
    line_target: Option<(u64, LineTarget)>,
    /// The lines of a diff picked with the pointer, which the line
    /// composer's target covers.
    line_selection: Option<LineSelection>,
    /// Whether the pointer is down on a diff, picking lines as it moves.
    picking_lines: bool,
    /// Comments on the lines picked, from a right click on them.
    line_menu: Entity<MenuState>,
    /// The line comment thread being replied to.
    reply_thread: Option<(u64, String)>,
    /// Resolved threads shown in full.
    expanded_threads: std::collections::HashSet<String>,
    /// The thread being resolved or reopened.
    resolving: Option<String>,
    /// The pull request a line comment is being sent on.
    posting_line: Option<u64>,
    /// Each pull request's commits, loaded when Commits is first shown.
    commits: std::collections::HashMap<u64, Commits>,
    /// What a pull request's detail shows below its description.
    section: DetailSection,
    merge_method: MergeMethod,
    /// The commit message being written for a merge.
    merge_message: Option<MergeMessage>,
    /// Delete branch as someone ticked or unticked it, for the pull
    /// request by number; until then it shows the host's own setting.
    delete_choice: Option<(u64, bool)>,
    /// What each pull request's host does with its branch by its own
    /// setting, once read.
    branch_settings: std::collections::HashMap<u64, merge_options::BranchSetting>,
    /// The repository's own setting, once read, on a host where it is the
    /// repository's and not each pull request's: read once, not per pull
    /// request.
    repository_setting: Option<merge_options::BranchSetting>,
    /// The branch that merged while checked out here.
    merged_here: Option<MergedHere>,
    /// The switch away from a merged branch, after which Clean Up
    /// Branches opens.
    clean_up_after: Option<SharedString>,
    /// The branches the selected pull request can be moved onto.
    base_menu: Entity<MenuState>,
    base_menu_for: Option<(u64, String, Vec<String>)>,
    /// The pull request whose base is being changed.
    setting_base: Option<u64>,
    /// The pull request being merged.
    merging: Option<u64>,
    /// What merging the selected pull request would meet, worked out from
    /// the local copies of its branches: see [`MergeKey`].
    merge_preview: Option<(MergeKey, Option<MergePreview>)>,
    merge_preview_task: Option<Task<()>>,
    /// The pull request whose branch the host is bringing up to date.
    updating_branch: Option<u64>,
    /// The pull request whose auto-merge is being turned on or off.
    setting_auto_merge: Option<u64>,
    /// A worktree to open once the operation checking a pull request out
    /// in it succeeds.
    open_after: Arc<Mutex<Option<(SharedString, PathBuf)>>>,
    _model_events: gpui_kit::Subscription,
    /// Why the last merge, comment or close failed, by item.
    action_error: Option<(u64, SharedString)>,
    /// The new comment, created on first render.
    composer: Option<Entity<TextareaState>>,
    /// The box around it that offers people for `@` and items for `#`.
    comment_box: Option<Entity<ComposerState>>,
    /// The item whose comment the composer holds, and the unsent comments
    /// of the others, so a draft stays with the item it was written for.
    composer_for: Option<u64>,
    unsent: std::collections::HashMap<u64, String>,
    /// Files being attached to each item's comment, by item.
    attaching: std::collections::HashMap<u64, usize>,
    /// The item whose comment is being sent.
    posting: Option<u64>,
    /// The item being closed or reopened.
    changing_state: Option<u64>,
    fork: ForkState,
    /// The pull request whose review is being sent.
    reviewing: Option<u64>,
    /// Reviews sent from here, by pull request.
    reviewed: std::collections::HashMap<u64, Verdict>,
    /// Line comments held back to send with a review, by pull request,
    /// with the head commit each was written on.
    drafts: std::collections::HashMap<u64, Vec<HeldComment>>,
    /// The account and repository unsent comments are kept on this Mac
    /// under, while one is shown: see [`crate::pending_comments`].
    unsent_scope: Option<String>,
    /// What was last kept on this Mac for each item, so an unchanged one
    /// isn't written again.
    unsent_kept: std::collections::HashMap<u64, Unsent>,
    /// Keeps the comment being written once typing pauses.
    keep_unsent: Option<Task<()>>,
    /// Counts the list's reads from the host, so an item's conversation,
    /// files, commits and checks are read again after one: see
    /// [`fresh::Stamp`].
    freshness: u64,
    /// What each item's parts were last read for.
    read_for: std::collections::HashMap<(u64, fresh::Part), fresh::Stamp>,
    /// When the list was last read from the host, so coming back to the
    /// window reads it again only once it may be out of date.
    listed_at: Option<Instant>,
    /// The head commit each pull request's shown files were read for: a
    /// line comment held back is written on that commit's lines, which may
    /// be older than the list's while newer files are still being read.
    files_head: std::collections::HashMap<u64, Option<String>>,
    /// Counts the changes made from here to a conversation or to line
    /// comments, so an answer asked for before one doesn't undo it.
    edits: u64,
    /// The selected item when a reread first page no longer holds it,
    /// kept listed so what is shown and being written stays.
    kept_shown: Option<u64>,
    /// The title and labels being edited.
    editing: Option<Editing>,
    /// The repository's labels, loaded when an edit first starts.
    repo_labels: Option<RepoLabels>,
    /// The item whose edit is being saved.
    saving_edit: Option<u64>,
    /// A label being added to the repository, and why the last one failed.
    creating_label: Option<String>,
    label_error: Option<SharedString>,
    create_label_task: Option<Task<()>>,
    /// Who can be asked to review, loaded when a pull request is first
    /// shown.
    candidates: Option<Candidates>,
    /// Asks someone to review the selected pull request.
    reviewers_menu: Entity<MenuState>,
    /// The pull request, and the reviewers, the menu was built for.
    reviewers_menu_for: Option<(u64, Vec<Reviewer>, Vec<String>)>,
    /// The pull request a reviewer is being asked on.
    requesting_review: Option<u64>,
    /// Where each pull request's reviews stand, by number, read when it is
    /// first shown and after a change to its reviewers.
    reviewer_states: std::collections::HashMap<u64, reviewers::ReviewerStates>,
    /// The teams that can be asked to review, where the host asks teams.
    teams: Option<reviewers::Teams>,
    /// Each shown reviewer's menu: remove, ask again, dismiss.
    reviewer_menus: Vec<(Reviewer, Entity<MenuState>)>,
    /// The pull request, reviewers and actions the menus were built for.
    reviewer_menus_for: Option<(u64, Vec<ReviewerStatus>, Vec<reviewers::ReviewerActions>)>,
    /// The pull request whose reviewers are being changed.
    changing_reviewers: Option<u64>,
    /// The review being dismissed, with the message why.
    dismissing: Option<reviewers::Dismissing>,
    /// Assigns the selected item to someone, or takes it off them.
    assignees_menu: Entity<MenuState>,
    /// The item, and its assignees, the menu was built for.
    assignees_menu_for: Option<(u64, Vec<String>)>,
    /// The item whose assignees are being changed.
    assigning: Option<u64>,
    /// The repository's open milestones, loaded when an item is first
    /// shown.
    milestones: Option<Milestones>,
    /// Puts the selected item in a milestone, or takes it out.
    milestone_menu: Entity<MenuState>,
    /// The item, and its milestone, the menu was built for.
    milestone_menu_for: Option<(u64, Option<u64>)>,
    /// The item whose milestone is being changed.
    setting_milestone: Option<u64>,
    /// The conversation comment being edited: its item, id and editor.
    comment_edit: Option<(u64, String, Entity<TextareaState>)>,
    /// The conversation comment waiting for its deletion to be confirmed.
    confirm_delete_comment: Option<(u64, String)>,
    /// The comment whose edit or deletion is being sent.
    saving_comment: Option<String>,
    /// The comment whose reaction picker is open.
    picking_reaction: Option<String>,
    /// The comment a reaction is being left on or taken back from.
    reacting: Option<String>,
    /// Reactions left from here, by comment id and reaction, to show as
    /// yours.
    my_reactions: std::collections::HashSet<(String, String)>,
    /// The pull request being made a draft, or ready for review.
    drafting: Option<u64>,
    tasks: Vec<Task<()>>,
    /// Files marked viewed in pull requests, and the commit each was last
    /// reviewed at.
    progress: ReviewProgress,
    saved_replies: SavedReplies,
    replies_menu: Entity<MenuState>,
    /// Searching the host from the filter.
    host_search: search::HostSearch,
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidates {
    Loading,
    Loaded(Vec<Person>),
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Milestones {
    Loading,
    Loaded(Vec<Milestone>),
    Failed(SharedString),
}

/// An item's title, description and labels while they are edited.
pub struct Editing {
    pub number: u64,
    pub title: Entity<InputState>,
    /// The description, in Markdown.
    pub body: Entity<TextareaState>,
    /// The chosen label names, in the order they were chosen.
    pub labels: Vec<String>,
    /// A label name to add to the repository.
    pub new_label: Entity<InputState>,
    _enter: gpui_kit::Subscription,
    _new_label_enter: gpui_kit::Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoLabels {
    Loading,
    Loaded(Vec<Label>),
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commits {
    Loading,
    Loaded(Vec<PullCommit>),
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Files {
    Loading,
    Loaded(Vec<ChangedFile>),
    Failed(SharedString),
}

/// Lines of a file's diff picked with the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LineSelection {
    number: u64,
    path: String,
    /// The row the picking started on.
    anchor: usize,
    /// The first and last rows picked.
    rows: (usize, usize),
}

/// How often running checks are read again.
const CHECKS_POLL: Duration = Duration::from_secs(20);
/// How long after starting checks again they are read, so the host has
/// queued them by then.
const RERUN_SETTLE: Duration = Duration::from_secs(3);

fn file_icon(change: FileChange) -> LucideIcon {
    match change {
        FileChange::Added => LucideIcon::FilePlus,
        FileChange::Removed => LucideIcon::FileMinus,
        FileChange::Modified => LucideIcon::FilePen,
        FileChange::Renamed => LucideIcon::FileSymlink,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checks {
    Loading,
    Loaded(Vec<Check>),
    Failed(SharedString),
}

/// One line for a set of checks, and the state it stands for: any failure,
/// else anything pending, else success.
pub(crate) fn checks_summary(checks: &[Check]) -> (CheckState, String) {
    let count = |state| checks.iter().filter(|c| c.state == state).count();
    let (failed, pending, passed) = (
        count(CheckState::Failure),
        count(CheckState::Pending),
        count(CheckState::Success),
    );
    let checks_word = |n: usize| if n == 1 { "check" } else { "checks" };
    if failed > 0 {
        (
            CheckState::Failure,
            format!("{failed} failing {}", checks_word(failed)),
        )
    } else if pending > 0 {
        (
            CheckState::Pending,
            format!("{pending} {} running", checks_word(pending)),
        )
    } else if passed > 0 {
        (CheckState::Success, "All checks passed".to_owned())
    } else if count(CheckState::Manual) > 0 {
        let manual = count(CheckState::Manual);
        (
            CheckState::Manual,
            format!("{manual} {} waiting to be run by hand", checks_word(manual)),
        )
    } else {
        (CheckState::Skipped, "All checks skipped".to_owned())
    }
}

pub(crate) fn check_icon(state: CheckState) -> LucideIcon {
    match state {
        CheckState::Success => LucideIcon::CircleCheck,
        CheckState::Failure => LucideIcon::CircleX,
        CheckState::Pending => LucideIcon::CircleDashed,
        CheckState::Skipped => LucideIcon::CircleMinus,
        CheckState::Manual => LucideIcon::CirclePlay,
    }
}

pub(crate) fn check_color(state: CheckState, cx: &App) -> gpui_kit::Hsla {
    let c = &UiTheme::read(cx).colors;
    match state {
        CheckState::Success => c.success,
        CheckState::Failure => c.destructive,
        CheckState::Pending => c.warning,
        CheckState::Skipped => c.muted_foreground,
        CheckState::Manual => c.info,
    }
    .into()
}

const MERGE_METHODS: [(MergeMethod, &str, &str); 3] = [
    (MergeMethod::Merge, "Merge", "Merge Pull Request"),
    (MergeMethod::Squash, "Squash", "Squash and Merge"),
    (MergeMethod::Rebase, "Rebase", "Rebase and Merge"),
];

impl EventEmitter<HostedEvent> for HostedView {}

impl HostedView {
    #[must_use]
    pub fn new(
        kind: HostedKind,
        model: Entity<RepositoryModel>,
        env: HostedEnv,
        cx: &mut Context<Self>,
    ) -> Self {
        let reviewers_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(280.)));
        let assignees_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(280.)));
        let milestone_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(280.)));
        let base_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(280.)));
        // A comment still being written is kept as the view or the app
        // goes, without waiting for typing to pause.
        cx.on_release(|this: &mut Self, cx| this.keep_written(cx))
            .detach();
        cx.on_app_quit(|this: &mut Self, cx| {
            this.keep_written(cx);
            async {}
        })
        .detach();
        let open_after: Arc<Mutex<Option<(SharedString, PathBuf)>>> = Arc::default();
        let model_events = cx.subscribe(&model, {
            let open_after = open_after.clone();
            move |this: &mut Self, _, event: &RepositoryEvent, cx| {
                let RepositoryEvent::OperationFinished { name, error, .. } = event else {
                    // A tab opened straight onto this view reads the remotes
                    // once the repository's first snapshot is in.
                    if matches!(event, RepositoryEvent::SnapshotChanged) && this.started {
                        this.activate(cx);
                    }
                    return;
                };
                this.operation_finished(name, error.is_some(), cx);
                let Ok(mut slot) = open_after.lock() else {
                    return;
                };
                if slot.as_ref().is_some_and(|(waiting, _)| waiting == name)
                    && let Some((_, path)) = slot.take()
                    && error.is_none()
                {
                    cx.emit(HostedEvent::OpenRepository(path));
                }
            }
        });
        let progress = ReviewProgress::load(env.accounts_path.with_file_name("viewed-files.json"));
        let saved_replies =
            SavedReplies::load(env.accounts_path.with_file_name("saved-replies.json"));
        let weak = cx.entity().downgrade();
        let replies_menu = cx.new(|cx| {
            MenuState::new(reply_items(&saved_replies.replies, &weak), cx).width(px(300.))
        });
        let line_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(220.)));
        Self {
            open_after,
            _model_events: model_events,
            kind,
            env,
            model,
            availability: Availability::NoRemote,
            filter: StateFilter::Open,
            involves: Involves::Everyone,
            query: String::new(),
            search: None,
            search_hint: "",
            items: Vec::new(),
            list: ListCache::default(),
            next: None,
            loading: false,
            seeking: None,
            error: None,
            selected: None,
            generation: 0,
            started: false,
            conversations: std::collections::HashMap::new(),
            events: std::collections::HashMap::new(),
            code_owners: None,
            code_owners_reads: 0,
            code_owners_for: None,
            opening_commit: 0,
            checks: std::collections::HashMap::new(),
            readiness: std::collections::HashMap::new(),
            readiness_refresh: None,
            checks_poll: None,
            rerunning: None,
            files: std::collections::HashMap::new(),
            file_facts: std::collections::HashMap::new(),
            line_comments: std::collections::HashMap::new(),
            line_composer: None,
            line_target: None,
            line_selection: None,
            picking_lines: false,
            line_menu,
            reply_thread: None,
            expanded_threads: std::collections::HashSet::new(),
            resolving: None,
            posting_line: None,
            commits: std::collections::HashMap::new(),
            section: DetailSection::Conversation,
            merge_method: MergeMethod::Merge,
            merge_message: None,
            delete_choice: None,
            branch_settings: std::collections::HashMap::new(),
            repository_setting: None,
            merged_here: None,
            clean_up_after: None,
            base_menu,
            base_menu_for: None,
            setting_base: None,
            merging: None,
            merge_preview: None,
            merge_preview_task: None,
            updating_branch: None,
            setting_auto_merge: None,
            action_error: None,
            composer: None,
            comment_box: None,
            composer_for: None,
            unsent: std::collections::HashMap::new(),
            attaching: std::collections::HashMap::new(),
            posting: None,
            changing_state: None,
            fork: ForkState::Idle,
            reviewing: None,
            reviewed: std::collections::HashMap::new(),
            drafts: std::collections::HashMap::new(),
            unsent_scope: None,
            unsent_kept: std::collections::HashMap::new(),
            keep_unsent: None,
            freshness: 0,
            read_for: std::collections::HashMap::new(),
            listed_at: None,
            files_head: std::collections::HashMap::new(),
            edits: 0,
            kept_shown: None,
            editing: None,
            repo_labels: None,
            saving_edit: None,
            creating_label: None,
            label_error: None,
            create_label_task: None,
            candidates: None,
            reviewers_menu,
            reviewers_menu_for: None,
            reviewer_states: std::collections::HashMap::new(),
            teams: None,
            reviewer_menus: Vec::new(),
            reviewer_menus_for: None,
            changing_reviewers: None,
            dismissing: None,
            requesting_review: None,
            assignees_menu,
            assignees_menu_for: None,
            assigning: None,
            milestones: None,
            milestone_menu,
            milestone_menu_for: None,
            setting_milestone: None,
            comment_edit: None,
            confirm_delete_comment: None,
            saving_comment: None,
            picking_reaction: None,
            reacting: None,
            my_reactions: std::collections::HashSet::new(),
            drafting: None,
            tasks: Vec::new(),
            progress,
            saved_replies,
            replies_menu,
            host_search: search::HostSearch::default(),
        }
    }

    #[must_use]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    #[must_use]
    pub fn kind(&self) -> HostedKind {
        self.kind
    }

    /// The remote and account the list reads, when there is one.
    #[must_use]
    pub fn target(&self) -> Option<&Target> {
        match &self.availability {
            Availability::Ready(target) => Some(target),
            _ => None,
        }
    }

    /// The selected pull request or issue's number, listed yet or not.
    #[must_use]
    pub fn selected_number(&self) -> Option<u64> {
        self.selected
    }

    #[must_use]
    pub fn selected(&self) -> Option<&Item> {
        self.item(self.selected?)
    }

    /// Item `number` of the list, if it holds it.
    fn item(&self, number: u64) -> Option<&Item> {
        self.list
            .positions
            .get(&number)
            .and_then(|&i| self.items.get(i))
            .filter(|item| item.number == number)
            // Should `items` have changed without `relist`.
            .or_else(|| self.items.iter().find(|item| item.number == number))
    }

    /// Item `number`, to change: the list works out again what it shows
    /// before it is next drawn.
    fn item_mut(&mut self, number: u64) -> Option<&mut Item> {
        self.list.stale = true;
        let i = *self.list.positions.get(&number)?;
        self.items.get_mut(i).filter(|item| item.number == number)
    }

    /// Works out again what the list shows, after the items, whose they are
    /// or the query change.
    fn relist(&mut self) {
        self.list = ListCache::new(&self.items, self.me(), self.involves, |item| {
            self.matches_filter(item)
        });
    }

    fn accounts(&self) -> Accounts {
        Accounts::load(self.env.accounts_path.clone(), self.env.store.clone())
    }

    /// Shown again: rereads the accounts and remotes, and loads the list
    /// the first time or when the repository it reads has changed.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        let accounts = self.accounts();
        let next = availability(self.model.read(cx).snapshot(), accounts.list());
        if next != self.availability || !self.started {
            self.availability = next;
            self.relist();
            self.started = true;
            self.selected = None;
            // These go by number, which another repository's pull
            // requests share.
            self.merge_message = None;
            self.merged_here = None;
            self.base_menu_for = None;
            self.delete_choice = None;
            self.branch_settings.clear();
            self.repository_setting = None;
            self.read_for.clear();
            self.conversations.clear();
            self.events.clear();
            self.files.clear();
            self.files_head.clear();
            self.line_comments.clear();
            self.file_facts.clear();
            // Another repository has its own.
            self.forget_code_owners();
            self.commits.clear();
            self.checks.clear();
            self.load_unsent(cx);
            self.restart_list(cx);
        } else if let Some(number) = self.selected {
            // Shown again: its merge may have moved on meanwhile.
            self.refresh_readiness(number, cx);
        }
    }

    /// The signed-in account's username on the host.
    fn me(&self) -> Option<&str> {
        match &self.availability {
            Availability::Ready(target) => Some(target.connected.account.username.as_str()),
            _ => None,
        }
    }

    /// The repository's page on its host, such as
    /// `https://github.com/ada/engine`.
    #[must_use]
    pub fn home(&self) -> Option<String> {
        let Availability::Ready(target) = &self.availability else {
            return None;
        };
        Some(
            match bonsai_providers::azure::Instance::parse(&target.connected.account.api_url)
                .filter(|_| target.connected.account.kind == ProviderKind::AzureDevOps)
            {
                // Azure DevOps Server's pages sit under its collection URL.
                Some(instance) => instance.web_home(&target.full_name),
                None => {
                    bonsai_providers::WebRepository::hosted(
                        target.connected.account.kind,
                        &target.host,
                        &target.full_name,
                    )
                    .home
                }
            },
        )
    }

    /// The host's page for `#number` of the repository shown, as an issue:
    /// GitHub and Gitea send a pull request's number on to the pull
    /// request.
    #[must_use]
    pub fn reference_url(&self, number: u64) -> Option<String> {
        let home = self.reference_home()?;
        Some(match self.provider_kind() {
            Some(ProviderKind::GitLab) => format!("{home}/-/issues/{number}"),
            Some(ProviderKind::AzureDevOps) => format!("{home}/{WORK_ITEMS}{number}"),
            _ => format!("{home}/issues/{number}"),
        })
    }

    /// The page `#12` references sit under: the repository's, or on Azure
    /// DevOps, whose `#12` is a work item, the project's.
    fn reference_home(&self) -> Option<String> {
        let home = self.home()?;
        Some(match self.provider_kind() {
            Some(ProviderKind::AzureDevOps) => match home.split_once("/_git/") {
                Some((project, _)) => project.to_owned(),
                None => home,
            },
            _ => home,
        })
    }

    /// The provider of the repository shown, once it is ready.
    #[must_use]
    pub fn provider_kind(&self) -> Option<ProviderKind> {
        match &self.availability {
            Availability::Ready(target) => Some(target.connected.account.kind),
            _ => None,
        }
    }

    /// A pull request's changed files, if they have been asked for.
    #[must_use]
    pub fn files(&self, number: u64) -> Option<&Files> {
        self.files.get(&number)
    }

    /// A pull request's commits, if they have been asked for.
    #[must_use]
    pub fn commits(&self, number: u64) -> Option<&Commits> {
        self.commits.get(&number)
    }

    fn load_commits(&mut self, cx: &mut Context<Self>) {
        if self.section != DetailSection::Commits {
            return;
        }
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let stamp = self.stamp(item);
        if item.pull.is_none()
            || (self.commits.contains_key(&number)
                && self.is_fresh(number, fresh::Part::Commits, &stamp))
        {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.commits.insert(number, Commits::Failed(error));
                return;
            }
        };
        self.reading(number, fresh::Part::Commits, stamp.clone());
        // Commits already shown stay until the new ones are in.
        if !matches!(self.commits.get(&number), Some(Commits::Loaded(_))) {
            self.commits.insert(number, Commits::Loading);
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.pull_commits(&api, &target.full_name, number).await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Commits, &stamp) {
                    return;
                }
                if result.is_err() && matches!(this.commits.get(&number), Some(Commits::Loaded(_)))
                {
                    return;
                }
                this.commits.insert(
                    number,
                    match result {
                        Ok(commits) => Commits::Loaded(commits),
                        Err(error) => Commits::Failed(error.to_string().into()),
                    },
                );
                cx.notify();
            });
        }));
    }

    /// Shows a pull request's commit in History when the repository has
    /// it, or on the host when it doesn't.
    pub fn open_commit(&mut self, commit: &PullCommit, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let commit = commit.clone();
        self.opening_commit += 1;
        let opening = self.opening_commit;
        let selected = self.selected;
        // Asking Git runs a process, so not on the main thread.
        let has = cx.background_spawn({
            let sha = commit.sha.clone();
            async move { repository.has_commit(&sha) }
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let has = has.await;
            let _ = this.update(cx, |this, cx| {
                if this.opening_commit != opening
                    || this.selected != selected
                    || this.section != DetailSection::Commits
                {
                    return;
                }
                if has {
                    cx.emit(HostedEvent::ShowCommit(commit.sha));
                } else if let Some(url) = &commit.web_url {
                    cx.open_url(url);
                }
            });
        }));
    }

    /// Reads the selected pull request's changed files when they show, or
    /// when `CODEOWNERS` needs them to say who should review; and, while
    /// they show, its line comments, viewed files and your last review.
    fn load_files(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        if item.pull.is_none() {
            return;
        }
        let number = item.number;
        let stamp = self.stamp(item);
        let head = item.pull.as_ref().and_then(|p| p.head_sha.clone());
        if self.code_owners_for != Some(self.code_owners_reads) {
            // Read once for the repository (and again on Reload), off the
            // main thread; the files load again once it's in, in case the
            // rules ask for them.
            self.code_owners_for = Some(self.code_owners_reads);
            let repository = self.model.read(cx).repository().clone();
            let read = cx.background_spawn(async move { repository.code_owners() });
            let reading = self.code_owners_reads;
            self.tasks.push(cx.spawn(async move |this, cx| {
                let owners = read.await;
                let _ = this.update(cx, |this, cx| {
                    if this.code_owners_reads == reading {
                        this.code_owners = owners;
                        this.load_files(cx);
                        cx.notify();
                    }
                });
            }));
        }
        // With code owners, the files also say who should review.
        let owned = self.code_owners.as_ref().is_some_and(|o| !o.is_empty());
        let showing = self.section == DetailSection::Files;
        if !showing && !owned {
            return;
        }
        if !(self.files.contains_key(&number) && self.is_fresh(number, fresh::Part::Files, &stamp))
        {
            self.read_files(number, stamp.clone(), head.clone(), cx);
        }
        if showing && !self.is_fresh(number, fresh::Part::Review, &stamp) {
            self.read_file_review(number, stamp, head, cx);
        }
    }

    /// Reads pull request `number`'s changed files for `stamp`.
    fn read_files(
        &mut self,
        number: u64,
        stamp: fresh::Stamp,
        head: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.files.insert(number, Files::Failed(error));
                return;
            }
        };
        self.reading(number, fresh::Part::Files, stamp.clone());
        // Files already shown stay until the new ones are in.
        if !matches!(self.files.get(&number), Some(Files::Loaded(_))) {
            self.files.insert(number, Files::Loading);
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .changed_files(&api, &target.full_name, number)
                .await;
            // Hashing a large pull request's diffs takes milliseconds, so
            // off the main thread.
            let (result, facts) = cx
                .background_spawn(async move {
                    let facts = result.as_ref().map_or_default(|files| {
                        files.iter().map(FileFacts::new).collect::<Vec<_>>()
                    });
                    (result, facts)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Files, &stamp) {
                    return;
                }
                if result.is_err() && matches!(this.files.get(&number), Some(Files::Loaded(_))) {
                    return;
                }
                if result.is_ok() {
                    this.files_head.insert(number, head);
                }
                this.file_facts.insert(number, facts);
                let files = match result {
                    Ok(files) => Files::Loaded(files),
                    Err(error) => Files::Failed(error.to_string().into()),
                };
                this.files.insert(number, files);
                cx.notify();
            });
        }));
    }

    /// Reads what the Files tab shows beside the files, all at once: the
    /// line comments, the host's viewed files and your last review.
    fn read_file_review(
        &mut self,
        number: u64,
        stamp: fresh::Stamp,
        head: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.reading(number, fresh::Part::Review, stamp.clone());
        let edits = self.edits;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let repo = target.full_name.as_str();
            let username = target.connected.account.username.as_str();
            // Without the host's viewed files, they're kept on this Mac.
            let views = async {
                if provider.can_sync_viewed() {
                    provider.viewed_files(&api, repo, number).await.ok()
                } else {
                    None
                }
            };
            let (comments, views, review) = futures::join!(
                provider.line_comments(&api, repo, number),
                views,
                provider.last_review(&api, repo, number, username),
            );
            // Without line comments the files still show.
            let comments = comments.unwrap_or_default();
            let review = review.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Review, &stamp) {
                    return;
                }
                if this.edits != edits {
                    // Asked before a line comment was sent or changed
                    // here, so it may lack it: read again.
                    this.invalidate(number, fresh::Part::Review);
                    cx.notify();
                    return;
                }
                if let Some(views) = views {
                    this.progress.set_host(number, views);
                }
                let reviewed_at = review
                    .as_ref()
                    .and_then(|r| r.submitted_at.as_deref())
                    .and_then(parse_time);
                this.progress.set_reviewed_at(number, reviewed_at);
                this.load_since_review(number, review.map(|r| r.commit), head, cx);
                this.line_comments.insert(number, comments);
                cx.notify();
            });
        }));
    }

    /// A pull request's line comments, once its files have loaded.
    #[must_use]
    pub fn line_comments(&self, number: u64) -> &[LineComment] {
        self.line_comments.get(&number).map_or(&[], Vec::as_slice)
    }

    /// A pull request's CI checks, if they have been asked for.
    #[must_use]
    pub fn checks(&self, number: u64) -> Option<&Checks> {
        self.checks.get(&number)
    }

    /// Loads the selected pull request's checks the first time it is shown.
    fn load_checks(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let Some(sha) = item.pull.as_ref().and_then(|p| p.head_sha.clone()) else {
            return;
        };
        let stamp = self.stamp(item);
        if self.checks.contains_key(&number) && self.is_fresh(number, fresh::Part::Checks, &stamp) {
            return;
        }
        self.reading(number, fresh::Part::Checks, stamp);
        // Checks already shown stay until the new ones are in.
        if !matches!(self.checks.get(&number), Some(Checks::Loaded(_))) {
            self.checks.insert(number, Checks::Loading);
        }
        self.fetch_checks(number, sha, cx);
    }

    /// Reads a pull request's checks, and again every little while as long
    /// as some are running and it is still selected.
    fn fetch_checks(&mut self, number: u64, sha: String, cx: &mut Context<Self>) {
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .pull_checks(&api, &target.full_name, number, &sha)
                .await;
            let _ = this.update(cx, |this, cx| {
                // The head moved on meanwhile: these are another commit's
                // checks, and the new head's are read on their own.
                if this.head_of(number).is_some_and(|head| head != sha) {
                    return;
                }
                // Checks already shown stay when reading them again fails.
                if result.is_err() && matches!(this.checks.get(&number), Some(Checks::Loaded(_))) {
                    return;
                }
                let running = result
                    .as_ref()
                    .is_ok_and(|checks| checks.iter().any(|c| c.state == CheckState::Pending));
                this.checks.insert(
                    number,
                    match result {
                        Ok(checks) => Checks::Loaded(checks),
                        Err(error) => Checks::Failed(error.to_string().into()),
                    },
                );
                if running && this.selected == Some(number) {
                    this.poll_checks(number, sha, CHECKS_POLL, cx);
                }
                cx.notify();
            });
        }));
    }

    fn poll_checks(&mut self, number: u64, sha: String, after: Duration, cx: &mut Context<Self>) {
        self.checks_poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(number) {
                    this.fetch_checks(number, sha, cx);
                    if this.readiness.contains_key(&number) {
                        this.fetch_readiness(number, cx);
                    }
                }
            });
        }));
    }

    /// Whether the selected pull request's host can start failed checks
    /// again.
    fn can_rerun_checks(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_rerun_checks())
    }

    /// Starts the selected pull request's failed checks again, then reads
    /// them once the host has queued them.
    pub fn rerun_failed_checks(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let Some(sha) = item.pull.as_ref().and_then(|p| p.head_sha.clone()) else {
            return;
        };
        if self.rerunning.is_some() {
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
        self.rerunning = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .rerun_failed_checks(&api, &target.full_name, &sha)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rerunning = None;
                match result {
                    Ok(_) => this.poll_checks(number, sha, RERUN_SETTLE, cx),
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
    }

    pub fn set_merge_method(&mut self, method: MergeMethod, cx: &mut Context<Self>) {
        self.merge_method = method;
        cx.notify();
    }

    /// The target, its API credential and its provider, or why there are none.
    fn session(&self) -> Result<(Target, String, Box<dyn Provider>), SharedString> {
        let Availability::Ready(target) = self.availability.clone() else {
            return Err("No account reads this repository.".into());
        };
        let token = match self.accounts().token(&target.connected) {
            Some(token) => token,
            None if crate::http::replaying() => Secret::new(""),
            None => return Err("This account has no token. Sign in again in Accounts.".into()),
        };
        let api = target.connected.api_token(&token);
        let provider = account_provider(&target.connected.account, self.env.client.clone());
        Ok((target, api, provider))
    }

    /// Who `CODEOWNERS` says owns `path`, joined for showing.
    #[must_use]
    pub fn file_owners(&self, path: &str) -> Option<String> {
        let owners = self.code_owners.as_ref()?.owners(path);
        (!owners.is_empty()).then(|| owners.join(" "))
    }

    /// Whether this account can ask for reviewers from here.
    #[must_use]
    pub fn can_request_reviewers(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_request_reviewers())
    }

    /// Who can be asked to review, once read.
    #[must_use]
    pub fn candidates(&self) -> Option<&Candidates> {
        self.candidates.as_ref()
    }

    fn load_candidates(&mut self, cx: &mut Context<Self>) {
        if self.candidates.is_some() || self.selected().is_none() {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        let wanted = match self.kind {
            HostedKind::PullRequests => provider.can_request_reviewers() || provider.can_assign(),
            HostedKind::Issues => provider.can_assign(),
        };
        if !wanted {
            return;
        }
        self.candidates = Some(Candidates::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.reviewer_candidates(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.candidates = Some(match result {
                    Ok(people) => Candidates::Loaded(people),
                    Err(error) => Candidates::Failed(error.to_string().into()),
                });
                this.reviewers_menu_for = None;
                this.assignees_menu_for = None;
                cx.notify();
            });
        }));
    }

    /// The people `CODEOWNERS` names for `item`'s changed files, by
    /// username, once its files are loaded: not teams or email addresses,
    /// and not its author.
    #[must_use]
    pub fn owners_of(&self, item: &Item) -> Vec<String> {
        let (Some(rules), Some(Files::Loaded(files))) =
            (self.code_owners.as_ref(), self.files.get(&item.number))
        else {
            return Vec::new();
        };
        rules.people(files.iter().map(|f| f.path.as_str()), &item.author.username)
    }

    /// The people who can still be asked to review `item`: not its author
    /// and not anyone already asked or who has reviewed it. Code owners of its changed files come
    /// first.
    #[must_use]
    pub fn reviewer_choices(&self, item: &Item) -> Vec<Person> {
        let Some(Candidates::Loaded(people)) = &self.candidates else {
            return Vec::new();
        };
        let asked = self.asked_reviewers(item);
        let mut choices = people
            .iter()
            .filter(|person| !person.username.eq_ignore_ascii_case(&item.author.username))
            .filter(|person| !reviewers::is_asked(&asked, person))
            .cloned()
            .collect::<Vec<_>>();
        let owners = self.owners_of(item);
        choices.sort_by_key(|person| {
            !owners
                .iter()
                .any(|owner| owner.eq_ignore_ascii_case(&person.username))
        });
        choices
    }

    /// Builds the reviewer menu for the selected pull request when it, or
    /// who it can offer, has changed.
    fn update_reviewers_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().filter(|item| item.pull.is_some()).cloned() else {
            return;
        };
        let asked = self.asked_reviewers(&item);
        let owners = self.owners_of(&item);
        let key = (item.number, asked, owners.clone());
        if self.reviewers_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.reviewers_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let choices = self.reviewer_choices(&item);
        let heading = MenuItem::label("hosted.reviewers.heading", "Request Review");
        let teams = self.team_items(&item, &this);
        let mut items: Vec<MenuItem> = if choices.is_empty() {
            let note = match &self.candidates {
                Some(Candidates::Loading) => "Loading…",
                Some(Candidates::Failed(_)) => "Couldn't load who can review.",
                _ => "No one else can review this.",
            };
            vec![heading, MenuItem::label("hosted.reviewers.none", note)]
        } else {
            std::iter::once(heading)
                .chain(choices.into_iter().enumerate().map(|(index, person)| {
                    let this = this.clone();
                    let username = person.username.clone();
                    let mut entry =
                        MenuItem::new(("hosted.reviewer.choice", index), person.name().to_owned());
                    let owner = owners
                        .iter()
                        .any(|owner| owner.eq_ignore_ascii_case(&person.username));
                    match (owner, person.display_name.is_some()) {
                        (true, true) => {
                            entry = entry.description(format!("{} · Code owner", person.username));
                        }
                        (true, false) => entry = entry.description("Code owner"),
                        (false, true) => entry = entry.description(person.username.clone()),
                        (false, false) => {}
                    }
                    entry.on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.request_review(&Reviewer::Person(username.clone()), cx);
                        });
                    })
                }))
                .collect()
        };
        items.extend(teams);
        self.reviewers_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Whether this account can assign pull requests and issues from here.
    #[must_use]
    pub fn can_assign(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_assign())
    }

    /// The people `item` can be assigned to, with the ones it is assigned
    /// to first, including any the candidate list leaves out.
    #[must_use]
    pub fn assignee_choices(&self, item: &Item) -> Vec<(String, Option<String>, bool)> {
        let mut choices: Vec<(String, Option<String>, bool)> = item
            .assignees
            .iter()
            .map(|name| (name.clone(), None, true))
            .collect();
        if let Some(Candidates::Loaded(people)) = &self.candidates {
            for person in people {
                if let Some(choice) = choices
                    .iter_mut()
                    .find(|(name, ..)| name.eq_ignore_ascii_case(&person.username))
                {
                    choice.1.clone_from(&person.display_name);
                } else {
                    choices.push((person.username.clone(), person.display_name.clone(), false));
                }
            }
        }
        choices
    }

    fn update_assignees_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let key = (item.number, item.assignees.clone());
        if self.assignees_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.assignees_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let heading = MenuItem::label("hosted.assignees.heading", "Assignees");
        let choices = self.assignee_choices(&item);
        let mut items = vec![heading];
        if choices.is_empty() {
            let note = match &self.candidates {
                Some(Candidates::Loading) => "Loading…",
                Some(Candidates::Failed(_)) => "Couldn't load who can be assigned.",
                _ => "No one can be assigned.",
            };
            items.push(MenuItem::label("hosted.assignees.none", note));
        }
        for (index, (username, display, assigned)) in choices.into_iter().enumerate() {
            let this = this.clone();
            let mut entry = MenuItem::new(
                ("hosted.assignee.choice", index),
                display.clone().unwrap_or_else(|| username.clone()),
            )
            .checked(assigned);
            if display.is_some() {
                entry = entry.description(username.clone());
            }
            items.push(entry.on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| this.toggle_assignee(&username, cx));
            }));
        }
        self.assignees_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Assigns the selected item to `username`, or takes it off them.
    pub fn toggle_assignee(&mut self, username: &str, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if self.assigning.is_some() {
            return;
        }
        let mut assignees = item.assignees.clone();
        if let Some(i) = assignees
            .iter()
            .position(|name| name.eq_ignore_ascii_case(username))
        {
            assignees.remove(i);
        } else {
            assignees.push(username.to_owned());
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let kind = self.item_kind();
        self.assigning = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_assignees(&api, &target.full_name, kind, number, &assignees)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.assigning = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.assignees = assignees;
                        }
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't change assignees: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether this account can edit and delete its line comment
    /// `comment` from here.
    #[must_use]
    pub fn can_edit_line_comment(&self, comment: &LineComment) -> bool {
        !comment.comment.id.is_empty()
            && self
                .me()
                .is_some_and(|me| comment.comment.author.username.eq_ignore_ascii_case(me))
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_edit_line_comments())
    }

    /// Whether this account can put pull requests and issues in
    /// milestones from here.
    #[must_use]
    pub fn can_set_milestone(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_set_milestone())
    }

    #[must_use]
    pub fn milestones(&self) -> Option<&Milestones> {
        self.milestones.as_ref()
    }

    fn load_milestones(&mut self, cx: &mut Context<Self>) {
        if self.milestones.is_some() || self.selected().is_none() {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        if !provider.can_set_milestone() {
            return;
        }
        self.milestones = Some(Milestones::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.milestones(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.milestones = Some(match result {
                    Ok(milestones) => Milestones::Loaded(milestones),
                    Err(error) => Milestones::Failed(error.to_string().into()),
                });
                this.milestone_menu_for = None;
                cx.notify();
            });
        }));
    }

    /// The milestones `item` can be put in: its own first when the open
    /// list leaves it out, such as a closed one.
    #[must_use]
    pub fn milestone_choices(&self, item: &Item) -> Vec<Milestone> {
        let mut choices = match &self.milestones {
            Some(Milestones::Loaded(milestones)) => milestones.clone(),
            _ => Vec::new(),
        };
        if let Some(current) = &item.milestone
            && !choices.iter().any(|m| m.id == current.id)
        {
            choices.insert(0, current.clone());
        }
        choices
    }

    fn update_milestone_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let current = item.milestone.as_ref().map(|m| m.id);
        let key = (item.number, current);
        if self.milestone_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.milestone_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let mut items = vec![MenuItem::label("hosted.milestone.heading", "Milestone")];
        let choices = self.milestone_choices(&item);
        if choices.is_empty() {
            let note = match &self.milestones {
                Some(Milestones::Loading) => "Loading…",
                Some(Milestones::Failed(_)) => "Couldn't load milestones.",
                _ => "This repository has no open milestones.",
            };
            items.push(MenuItem::label("hosted.milestone.none", note));
        }
        for (index, milestone) in choices.into_iter().enumerate() {
            let this = this.clone();
            let mut entry =
                MenuItem::new(("hosted.milestone.choice", index), milestone.title.clone())
                    .checked(current == Some(milestone.id));
            if let Some(due) = &milestone.due_on {
                entry = entry.description(due_text(due));
            }
            items.push(entry.on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.set_milestone(Some(milestone.clone()), cx);
                });
            }));
        }
        if current.is_some() {
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new("hosted.milestone.clear", "Remove from Milestone").on_click(
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.set_milestone(None, cx));
                    },
                ),
            );
        }
        self.milestone_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Puts the selected item in `milestone`, or takes it out of its
    /// milestone with `None`. Choosing the milestone it is in takes it out.
    pub fn set_milestone(&mut self, milestone: Option<Milestone>, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if self.setting_milestone.is_some() {
            return;
        }
        let current = item.milestone.as_ref().map(|m| m.id);
        let milestone = milestone.filter(|m| Some(m.id) != current);
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let kind = self.item_kind();
        let id = milestone.as_ref().map(|m| m.id);
        self.setting_milestone = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_milestone(&api, &target.full_name, kind, number, id)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.setting_milestone = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.milestone = milestone;
                        }
                    }
                    Err(error) => {
                        this.action_error = Some((
                            number,
                            format!("Couldn't change the milestone: {error}").into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether this account can make pull requests drafts, or ready.
    #[must_use]
    pub fn can_set_draft(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_set_draft())
    }

    /// Makes the selected pull request a draft, or marks it ready for
    /// review.
    pub fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if item.pull.is_none() || self.drafting.is_some() {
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
        self.drafting = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_draft(&api, &target.full_name, number, draft)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.drafting = None;
                match result {
                    Ok(title) => {
                        if let Some(item) = this.item_mut(number) {
                            item.state = if draft {
                                ItemState::Draft
                            } else {
                                ItemState::Open
                            };
                            if let Some(title) = title {
                                item.title = title;
                            }
                        }
                        this.refresh_readiness(number, cx);
                    }
                    Err(error) => {
                        let what = if draft {
                            "make this a draft"
                        } else {
                            "mark this ready for review"
                        };
                        this.action_error =
                            Some((number, format!("Couldn't {what}: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Asks `reviewer`, a person or a team, to review the selected pull
    /// request.
    pub fn request_review(&mut self, reviewer: &Reviewer, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if item.pull.is_none() || self.requesting_review.is_some() {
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
        self.requesting_review = Some(number);
        self.action_error = None;
        cx.notify();
        let reviewer = reviewer.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .request_reviewers(
                    &api,
                    &target.full_name,
                    number,
                    std::slice::from_ref(&reviewer),
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.requesting_review = None;
                match result {
                    Ok(()) => {
                        if let Some(pull) =
                            this.item_mut(number).and_then(|item| item.pull.as_mut())
                        {
                            pull.reviewers.push(reviewer.clone());
                        }
                        this.fetch_reviewer_states(number, cx);
                        this.refresh_readiness(number, cx);
                    }
                    Err(error) => {
                        this.action_error = Some((
                            number,
                            format!("Couldn't ask {} to review: {error}", reviewer.name()).into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn item_kind(&self) -> ItemKind {
        match self.kind {
            HostedKind::PullRequests => ItemKind::PullRequest,
            HostedKind::Issues => ItemKind::Issue,
        }
    }

    /// The new line comment's editor.
    #[must_use]
    pub fn line_composer(&self) -> Option<&Entity<TextareaState>> {
        self.line_composer.as_ref()
    }

    /// Opens a comment box under a line of the selected pull request's diff,
    /// or closes it with `None`.
    pub fn set_line_target(&mut self, target: Option<LineTarget>, cx: &mut Context<Self>) {
        self.line_target = self.selected.zip(target);
        self.line_selection = None;
        self.reply_thread = None;
        self.action_error = None;
        cx.notify();
    }

    /// Whether a line comment can cover several lines on this host.
    #[must_use]
    pub fn can_comment_on_line_ranges(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .can_comment_on_line_ranges()
            }
            _ => false,
        }
    }

    /// Picks lines `anchor` to `head` (rows of the diff of the selected
    /// pull request's file at `path`, counted from its first `@@`) and
    /// opens the comment box under the last. The lines stay in the
    /// anchor's hunk, and on a host without ranges only `head` is picked.
    pub fn select_lines(&mut self, path: &str, anchor: usize, head: usize, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some(Files::Loaded(files)) = self.files(number) else {
            return;
        };
        let Some(file) = files.iter().find(|f| f.path == path) else {
            return;
        };
        let anchor = if self.can_comment_on_line_ranges() {
            anchor
        } else {
            head
        };
        let Some((rows, target)) = range_target(file, anchor, head) else {
            return;
        };
        let selection = LineSelection {
            number,
            path: path.to_owned(),
            anchor,
            rows,
        };
        if self.line_selection.as_ref() == Some(&selection)
            && self.line_target.as_ref().is_some_and(|(_, t)| *t == target)
        {
            return;
        }
        self.line_target = Some((number, target));
        self.line_selection = Some(selection);
        self.reply_thread = None;
        self.action_error = None;
        self.update_line_menu(cx);
        cx.notify();
    }

    /// Picks lines from the pointer: a press starts at `row`, Shift
    /// extends the lines already picked to it, and so does moving while
    /// pressed.
    fn pick_line(&mut self, path: &str, row: usize, extend: bool, cx: &mut Context<Self>) {
        let anchor = self
            .line_selection
            .as_ref()
            .filter(|s| extend && Some(s.number) == self.selected && s.path == path)
            .map_or(row, |s| s.anchor);
        self.select_lines(path, anchor, row, cx);
    }

    /// The rows of a file's diff the picked lines cover, first and last.
    #[must_use]
    pub fn selected_rows(&self, number: u64, path: &str) -> Option<(usize, usize)> {
        self.line_selection
            .as_ref()
            .filter(|s| s.number == number && s.path == path)
            .map(|s| s.rows)
    }

    fn update_line_menu(&mut self, cx: &mut Context<Self>) {
        let Some((_, target)) = &self.line_target else {
            return;
        };
        let label = target_lines_text(target);
        let comment = cx.entity().downgrade();
        let mut items = vec![
            MenuItem::new(
                "hosted.line-menu.comment",
                format!("Comment on {}", capitalize(&label)),
            )
            .icon(LucideIcon::MessageSquarePlus)
            .on_click(move |_, window, cx| {
                let _ = comment.update(cx, |this, cx| this.focus_line_composer(window, cx));
            }),
        ];
        if self.can_suggest() && self.target_lines_text().is_some() {
            let suggest = cx.entity().downgrade();
            items.push(
                MenuItem::new("hosted.line-menu.suggest", "Suggest a Change")
                    .icon(LucideIcon::FilePenLine)
                    .on_click(move |_, window, cx| {
                        let _ = suggest.update(cx, |this, cx| this.insert_suggestion(window, cx));
                    }),
            );
        }
        self.line_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    fn focus_line_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(composer) = &self.line_composer {
            composer.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Opens a reply box under a line comment thread, or closes it.
    pub fn set_reply_thread(&mut self, thread: Option<String>, cx: &mut Context<Self>) {
        self.reply_thread = self.selected.zip(thread);
        self.line_target = None;
        self.line_selection = None;
        self.action_error = None;
        cx.notify();
    }

    /// Shows a resolved thread in full, or folds it again.
    pub fn toggle_thread_expanded(&mut self, thread: &str, cx: &mut Context<Self>) {
        if !self.expanded_threads.remove(thread) {
            self.expanded_threads.insert(thread.to_owned());
        }
        cx.notify();
    }

    /// Resolves a line comment thread of the selected pull request, or
    /// reopens it when resolved.
    pub fn toggle_thread_resolved(&mut self, thread: &str, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some(current) = self
            .line_comments(number)
            .iter()
            .find(|c| c.thread == thread)
            .map(|c| c.resolved)
        else {
            return;
        };
        if self.resolving.is_some() {
            return;
        }
        let (repo, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let thread = thread.to_owned();
        self.resolving = Some(thread.clone());
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_thread_resolved(&api, &repo.full_name, number, &thread, !current)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.resolving = None;
                match result {
                    Ok(()) => {
                        this.edits += 1;
                        for comment in this.line_comments.entry(number).or_default() {
                            if comment.thread == thread {
                                comment.resolved = !current;
                            }
                        }
                        this.expanded_threads.remove(&thread);
                        this.refresh_readiness(number, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Sends the line composer's text as a reply in the chosen thread.
    pub fn send_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((number, thread)), Some(composer)) =
            (self.reply_thread.clone(), self.line_composer.clone())
        else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() || self.posting_line.is_some() {
            return;
        }
        let Some(root) = self
            .line_comments(number)
            .iter()
            .find(|c| c.thread == thread)
            .cloned()
        else {
            return;
        };
        let (repo, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.posting_line = Some(number);
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .reply_to_thread(&api, &repo.full_name, number, &thread, &body)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.posting_line = None;
                match result {
                    Ok(comment) => {
                        this.edits += 1;
                        let comments = this.line_comments.entry(number).or_default();
                        // After the thread's last comment.
                        let at = comments
                            .iter()
                            .rposition(|c| c.thread == thread)
                            .map_or(comments.len(), |i| i + 1);
                        comments.insert(at, LineComment { comment, ..root });
                        this.reply_thread = None;
                        composer.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Sends the line composer's text as a comment on the chosen line.
    pub fn send_line_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((number, target)), Some(composer)) =
            (self.line_target.clone(), self.line_composer.clone())
        else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() || self.posting_line.is_some() {
            return;
        }
        let Some(sha) = self
            .items
            .iter()
            .find(|i| i.number == number)
            .and_then(|i| i.pull.as_ref())
            .and_then(|p| p.head_sha.clone())
        else {
            return;
        };
        let (repo, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.posting_line = Some(number);
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .add_line_comment(&api, &repo.full_name, number, &sha, &target, &body)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.posting_line = None;
                match result {
                    Ok(comment) => {
                        this.edits += 1;
                        this.line_comments.entry(number).or_default().push(comment);
                        this.line_target = None;
                        this.line_selection = None;
                        composer.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The review sent from here on a pull request, if any.
    #[must_use]
    pub fn reviewed(&self, number: u64) -> Option<Verdict> {
        self.reviewed.get(&number).copied()
    }

    /// Whether the host can ask for changes, asked without reading the
    /// account's token, since it is shown on every frame.
    fn can_request_changes(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .can_request_changes()
            }
            _ => false,
        }
    }

    /// Approves the selected pull request, or asks for changes, with the
    /// composer's text as the review's message and the line comments held
    /// back for it.
    pub fn review(&mut self, verdict: Verdict, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_review(Some(verdict), window, cx);
    }

    /// The text of the lines the line composer is open on, when they start
    /// and end on the new side of the diff: what a suggested change starts
    /// from. Removed lines in between are left out.
    #[must_use]
    pub fn target_lines_text(&self) -> Option<String> {
        let (number, target) = self.line_target.as_ref()?;
        let last = target.new_line?;
        let first = match target.start {
            Some(start) => start.new_line?,
            None => last,
        };
        let Some(Files::Loaded(files)) = self.files(*number) else {
            return None;
        };
        let patch = files
            .iter()
            .find(|f| f.path == target.path)?
            .patch
            .as_ref()?;
        let lines: Vec<&str> = patch
            .lines()
            .zip(line_numbers_iter(patch))
            .filter(|(line, (_, new))| {
                new.is_some_and(|n| (first..=last).contains(&n)) && !line.starts_with('-')
            })
            .map(|(line, _)| line_text(line))
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Whether the host turns a ```` ```suggestion ```` block into a change
    /// the author can apply.
    fn can_suggest(&self) -> bool {
        matches!(
            self.provider_kind(),
            Some(ProviderKind::GitHub | ProviderKind::GitLab)
        )
    }

    /// Puts a suggested change for the lines into the line composer,
    /// starting from the lines as they are, after anything already written.
    pub fn insert_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(lines), Some(composer)) = (self.target_lines_text(), self.line_composer.clone())
        else {
            return;
        };
        // GitHub replaces the comment's lines; GitLab counts the lines
        // above the comment's last line that the change replaces too.
        let above = self
            .line_target
            .as_ref()
            .and_then(|(_, t)| Some(t.new_line? - t.start?.new_line?))
            .unwrap_or(0);
        let fence = if above > 0 && self.provider_kind() == Some(ProviderKind::GitLab) {
            format!("```suggestion:-{above}+0")
        } else {
            "```suggestion".to_owned()
        };
        let current = composer.read(cx).value().to_string();
        let block = format!("{fence}\n{lines}\n```");
        let next = if current.trim().is_empty() {
            block
        } else {
            format!("{}\n\n{block}", current.trim_end())
        };
        composer.update(cx, |input, cx| {
            input.set_value(next, window, cx);
            input.focus(window, cx);
        });
    }

    /// Holds the line composer's text back to send with a review, instead
    /// of sending it now.
    pub fn add_to_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((number, target)), Some(composer)) =
            (self.line_target.clone(), self.line_composer.clone())
        else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() {
            return;
        }
        self.hold_draft(number, DraftComment { target, body }, cx);
        self.line_target = None;
        self.line_selection = None;
        composer.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Takes a held-back line comment out of the review.
    pub fn remove_draft(&mut self, number: u64, index: usize, cx: &mut Context<Self>) {
        if let Some(drafts) = self.drafts.get_mut(&number)
            && index < drafts.len()
        {
            drafts.remove(index);
            if drafts.is_empty() {
                self.drafts.remove(&number);
            }
            self.keep_unsent_now(number, cx);
            cx.notify();
        }
    }

    /// Drops every line comment held back for pull request `number`.
    pub fn discard_drafts(&mut self, number: u64, cx: &mut Context<Self>) {
        self.drafts.remove(&number);
        self.keep_unsent_now(number, cx);
        cx.notify();
    }

    /// Sends a review of the selected pull request: the held-back line
    /// comments, and the composer's text with `verdict`, or as a comment
    /// when there is none.
    pub fn submit_review(
        &mut self,
        verdict: Option<Verdict>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if item.pull.is_none() || !item.state.is_open() || self.reviewing.is_some() {
            return;
        }
        let number = item.number;
        // Ones written on an older commit stay behind: their lines may hold
        // something else now.
        let sent: Vec<HeldComment> = self
            .drafts(number)
            .iter()
            .filter(|d| !self.is_stale_draft(number, d))
            .cloned()
            .collect();
        let drafts: Vec<DraftComment> = sent.iter().map(|d| d.draft.clone()).collect();
        if verdict == Some(Verdict::RequestChanges) && body.is_empty() {
            return;
        }
        if verdict.is_none() && drafts.is_empty() && body.is_empty() {
            return;
        }
        let Some(sha) = item.pull.as_ref().and_then(|p| p.head_sha.clone()) else {
            return;
        };
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.reviewing = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .submit_review(
                    &api,
                    &target.full_name,
                    number,
                    &sha,
                    verdict,
                    &body,
                    &drafts,
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reviewing = None;
                match result {
                    Ok(()) => {
                        if let Some(verdict) = verdict {
                            this.reviewed.insert(number, verdict);
                        }
                        this.refresh_readiness(number, cx);
                        if !drafts.is_empty() {
                            // Only the ones sent go: one added meanwhile
                            // stays, whatever the head is by now.
                            if let Some(held) = this.drafts.get_mut(&number) {
                                for sent in &sent {
                                    if let Some(at) = held.iter().position(|d| d == sent) {
                                        held.remove(at);
                                    }
                                }
                                if held.is_empty() {
                                    this.drafts.remove(&number);
                                }
                            }
                            this.keep_unsent_now(number, cx);
                            // Read the line comments again, now with these.
                            this.invalidate(number, fresh::Part::Review);
                            this.load_files(cx);
                        }
                        if !body.is_empty() {
                            // The review's message joins the conversation.
                            this.invalidate(number, fresh::Part::Conversation);
                            this.clear_sent(number, window, cx);
                        }
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether the selected item can be closed, or reopened, from Bonsai.
    fn can_change_state(&self, item: &Item) -> bool {
        match item.state {
            ItemState::Open | ItemState::Draft => true,
            ItemState::Merged => false,
            // Bitbucket can't reopen a declined pull request.
            ItemState::Closed => {
                !(item.pull.is_some()
                    && matches!(&self.availability, Availability::Ready(t)
                    if t.connected.account.kind == ProviderKind::Bitbucket))
            }
        }
    }

    fn viewed_key(&self, number: u64) -> Option<String> {
        match &self.availability {
            Availability::Ready(target) => Some(ReviewProgress::key(&target.full_name, number)),
            _ => None,
        }
    }

    /// Whether `file` of pull request `number` is marked viewed, at its
    /// current diff: on GitHub, as GitHub has it.
    #[must_use]
    pub fn is_viewed(&self, number: u64, file: &ChangedFile) -> bool {
        let Some(key) = self.viewed_key(number) else {
            return false;
        };
        self.progress.is_viewed(&key, number, file)
    }

    /// Whether `file` of pull request `number` was marked viewed but has
    /// changed since.
    #[must_use]
    pub fn changed_since_viewed(&self, number: u64, file: &ChangedFile) -> bool {
        let Some(key) = self.viewed_key(number) else {
            return false;
        };
        self.progress.changed_since_viewed(&key, number, file)
    }

    /// Whether the host keeps which of pull request `number`'s files are
    /// viewed, rather than this Mac.
    #[must_use]
    pub fn viewed_on_host(&self, number: u64) -> bool {
        self.progress.on_host(number)
    }

    /// Why the last viewed mark on pull request `number` didn't reach the
    /// host.
    #[must_use]
    pub fn viewed_error(&self, number: u64) -> Option<&SharedString> {
        self.progress.error(number)
    }

    /// Marks a file of pull request `number` viewed, which folds its diff,
    /// or not viewed. On GitHub the mark is sent there too.
    pub fn set_viewed(
        &mut self,
        number: u64,
        file: &ChangedFile,
        viewed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.viewed_key(number) else {
            return;
        };
        if let Some(mark) = self.progress.set(&key, number, file, viewed) {
            self.send_viewed(number, mark, cx);
        }
        cx.notify();
    }

    /// Sends a viewed mark to the host. Marks of one file go one at a time,
    /// so a quick second click can't arrive before the first: once this one
    /// is answered, whatever the file has become since is sent after it.
    fn send_viewed(&mut self, number: u64, mark: HostMark, cx: &mut Context<Self>) {
        match self.session() {
            Ok((_, api, provider)) => {
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let error = provider
                        .set_file_viewed(&api, &mark.pull_id, &mark.path, mark.viewed)
                        .await
                        .err()
                        .map(|error| SharedString::from(error.to_string()));
                    let _ = this.update(cx, |this, cx| {
                        if let Some(next) = this.progress.settled(number, &mark, error) {
                            this.send_viewed(number, next, cx);
                        }
                        cx.notify();
                    });
                }));
            }
            Err(error) => {
                self.progress.settled(number, &mark, Some(error));
            }
        }
    }

    /// Keeps `reviewed`, the commit your last review of pull request
    /// `number` was of, when the local repository has it in `head`'s
    /// history, so Files can compare them. After a force-push it isn't:
    /// Compare would show everything since the two split, not what changed
    /// since the review.
    fn load_since_review(
        &mut self,
        number: u64,
        reviewed: Option<String>,
        head: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(reviewed), Some(head)) = (reviewed, head) else {
            self.progress.set_since_review(number, None);
            return;
        };
        if reviewed == head {
            self.progress.set_since_review(number, None);
            return;
        }
        let repository = self.model.read(cx).repository().clone();
        let check = cx.background_spawn(async move {
            repository.is_ancestor(&reviewed, &head).then_some(reviewed)
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let found = check.await;
            let _ = this.update(cx, |this, cx| {
                this.progress.set_since_review(number, found);
                cx.notify();
            });
        }));
    }

    /// The commit your last review of pull request `number` was of and its
    /// head, when the local repository has both, they differ, and the head
    /// builds on the reviewed commit.
    #[must_use]
    pub fn since_last_review(&self, number: u64) -> Option<(String, String)> {
        let base = self.progress.since_review(number)?;
        let head = self
            .items
            .iter()
            .find(|item| item.number == number)?
            .pull
            .as_ref()?
            .head_sha
            .clone()?;
        Some((base.to_owned(), head))
    }

    /// Opens Compare with what changed on pull request `number` since your
    /// last review.
    pub fn compare_since_review(
        &mut self,
        number: u64,
        base: String,
        head: String,
        cx: &mut Context<Self>,
    ) {
        let short = |sha: String| sha.chars().take(12).collect::<String>();
        cx.emit(HostedEvent::CompareSinceReview {
            number,
            base: short(base),
            head: short(head),
            reviewed_at: self.progress.reviewed_at(number),
        });
    }

    /// Whether the repository can be forked into the signed-in account: it
    /// isn't the account's own and no remote points at its fork yet.
    #[must_use]
    pub fn can_fork(&self, cx: &App) -> bool {
        let Ok((target, _, provider)) = self.session() else {
            return false;
        };
        if !provider.can_fork() {
            return false;
        }
        let me = &target.connected.account.username;
        let Some((owner, name)) = target.full_name.rsplit_once('/') else {
            return false;
        };
        if owner.eq_ignore_ascii_case(me) {
            return false;
        }
        let mine = format!("{me}/{name}");
        !self.model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot.remotes.iter().any(|remote| {
                remote
                    .fetch_url
                    .as_deref()
                    .and_then(hosted_repository)
                    .is_some_and(|(host, full_name)| {
                        host.eq_ignore_ascii_case(&target.host)
                            && full_name.eq_ignore_ascii_case(&mine)
                    })
            })
        })
    }

    /// What the last fork did, if one ran: whether it worked, and a note.
    #[must_use]
    pub fn fork_notice(&self) -> Option<(bool, &SharedString)> {
        match &self.fork {
            ForkState::Done(ok, text) => Some((*ok, text)),
            _ => None,
        }
    }

    /// Forks the repository into the signed-in account and adds the fork
    /// as a remote named after the account, over the same protocol as the
    /// repository's remote.
    pub fn fork(&mut self, cx: &mut Context<Self>) {
        if self.fork == ForkState::Forking || !self.can_fork(cx) {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.fork = ForkState::Done(false, error);
                cx.notify();
                return;
            }
        };
        let snapshot = self.model.read(cx).snapshot();
        let ssh = snapshot
            .and_then(|s| s.remotes.iter().find(|r| r.name == target.remote))
            .and_then(|r| r.fetch_url.as_deref())
            .is_some_and(|url| url.starts_with("git@") || url.starts_with("ssh://"));
        let me = target.connected.account.username.clone();
        let taken = |name: &str| snapshot.is_some_and(|s| s.remotes.iter().any(|r| r.name == name));
        let remote = [me.as_str(), "fork"]
            .into_iter()
            .map(str::to_owned)
            .chain((2..100).map(|n| format!("fork-{n}")))
            .find(|name| !taken(name))
            .unwrap_or_else(|| "fork".to_owned());
        self.fork = ForkState::Forking;
        cx.notify();
        let model = self.model.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.fork(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(fork) => {
                        let url = if ssh {
                            fork.clone_ssh.clone().unwrap_or(fork.clone_https.clone())
                        } else {
                            fork.clone_https.clone()
                        };
                        let name = remote.clone();
                        model.update(cx, |model, cx| {
                            model.run(
                                format!("Add remote {name}"),
                                move |repository| repository.add_remote(&name, &url),
                                cx,
                            );
                        });
                        this.fork = ForkState::Done(
                            true,
                            format!(
                                "Forked to {}. It's the remote {remote}: push a branch there to open a pull request from it.",
                                fork.full_name
                            )
                            .into(),
                        );
                    }
                    Err(error) => {
                        this.fork =
                            ForkState::Done(false, format!("Couldn't fork: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether the selected issue can be closed as not planned.
    fn can_close_not_planned(&self, item: &Item) -> bool {
        self.kind == HostedKind::Issues
            && item.state.is_open()
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_close_not_planned())
    }

    /// Closes the selected issue as not planned rather than done.
    pub fn close_not_planned(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if !self.can_close_not_planned(&item) || self.changing_state.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((item.number, error));
                cx.notify();
                return;
            }
        };
        let number = item.number;
        self.changing_state = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .close_not_planned(&api, &target.full_name, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.changing_state = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.state = ItemState::Closed;
                            item.not_planned = true;
                        }
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Closes the selected item when it is open, and reopens it when closed.
    pub fn toggle_open(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if !self.can_change_state(&item) || self.changing_state.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((item.number, error));
                cx.notify();
                return;
            }
        };
        let number = item.number;
        let open = !item.state.is_open();
        let kind = self.item_kind();
        self.changing_state = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_open(&api, &target.full_name, kind, number, open)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.changing_state = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.state = if open {
                                ItemState::Open
                            } else {
                                ItemState::Closed
                            };
                            item.not_planned = false;
                        }
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether the host has an issue tracker, for New Issue.
    #[must_use]
    pub fn has_issues(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone()).has_issues()
            }
            _ => true,
        }
    }

    /// Whether this repository's provider has labels.
    #[must_use]
    pub fn supports_labels(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .capabilities()
                    .labels
            }
            _ => false,
        }
    }

    /// The title and labels being edited, if any.
    #[must_use]
    pub fn editing(&self) -> Option<&Editing> {
        self.editing.as_ref()
    }

    /// The repository's labels, once an edit has asked for them.
    #[must_use]
    pub fn repo_labels(&self) -> Option<&RepoLabels> {
        self.repo_labels.as_ref()
    }

    /// Starts editing the selected item's title, description and labels.
    pub fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Title");
            input.set_value(item.title.clone(), window, cx);
            input
        });
        cx.observe(&title, |_, _, cx| cx.notify()).detach();
        title.update(cx, |input, cx| input.focus(window, cx));
        let body = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .rows(8)
                .placeholder("Describe it (Markdown)");
            input.set_value(item.body.clone(), window, cx);
            input
        });
        cx.observe(&body, |_, _, cx| cx.notify()).detach();
        // Enter in the title saves.
        let enter = cx.subscribe(&title, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_edit(cx);
            }
        });
        let new_label = cx.new(|cx| InputState::new(window, cx).placeholder("New label"));
        cx.observe(&new_label, |_, _, cx| cx.notify()).detach();
        let new_label_enter = cx.subscribe_in(
            &new_label,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_label(window, cx);
                }
            },
        );
        self.editing = Some(Editing {
            number: item.number,
            title,
            body,
            labels: item.labels.iter().map(|l| l.name.clone()).collect(),
            new_label,
            _enter: enter,
            _new_label_enter: new_label_enter,
        });
        self.label_error = None;
        self.action_error = None;
        if self.supports_labels() && !matches!(self.repo_labels, Some(RepoLabels::Loaded(_))) {
            self.load_repo_labels(cx);
        }
        cx.notify();
    }

    fn load_repo_labels(&mut self, cx: &mut Context<Self>) {
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.repo_labels = Some(RepoLabels::Failed(error));
                return;
            }
        };
        self.repo_labels = Some(RepoLabels::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.repo_labels(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.repo_labels = Some(match result {
                    Ok(labels) => RepoLabels::Loaded(labels),
                    Err(error) => RepoLabels::Failed(error.to_string().into()),
                });
                cx.notify();
            });
        }));
    }

    /// Stops editing without saving.
    pub fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        cx.notify();
    }

    /// Adds a label to the edit, or takes it off.
    pub fn toggle_edit_label(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.as_mut() else {
            return;
        };
        if let Some(i) = editing.labels.iter().position(|l| l == name) {
            editing.labels.remove(i);
        } else {
            editing.labels.push(name.to_owned());
        }
        cx.notify();
    }

    /// Whether labels can be added to the repository from the editor.
    #[must_use]
    pub fn can_create_labels(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_create_labels())
    }

    /// Why the last label couldn't be added, if it couldn't.
    #[must_use]
    pub fn label_error(&self) -> Option<&SharedString> {
        self.label_error.as_ref()
    }

    /// Adds the label named in the editor to the repository and to the
    /// edit. A name the repository already has is just chosen.
    pub fn create_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating_label.is_some() {
            return;
        }
        let Some(editing) = self.editing.as_ref() else {
            return;
        };
        let name = editing.new_label.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let input = editing.new_label.clone();
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.label_error = None;
        let existing = self.selected().and_then(|item| {
            self.label_choices(item)
                .into_iter()
                .find(|label| label.name.eq_ignore_ascii_case(&name))
        });
        if let Some(label) = existing {
            if self
                .editing
                .as_ref()
                .is_some_and(|editing| !editing.labels.contains(&label.name))
            {
                self.toggle_edit_label(&label.name, cx);
            }
            cx.notify();
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.label_error = Some(error);
                cx.notify();
                return;
            }
        };
        let color = label_color_for(&name);
        self.creating_label = Some(name.clone());
        cx.notify();
        self.create_label_task = Some(cx.spawn(async move |this, cx| {
            let result = provider
                .create_label(&api, &target.full_name, &name, color)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.creating_label = None;
                this.create_label_task = None;
                match result {
                    Ok(label) => {
                        if let Some(RepoLabels::Loaded(labels)) = &mut this.repo_labels {
                            labels.push(label.clone());
                        } else {
                            this.repo_labels = Some(RepoLabels::Loaded(vec![label.clone()]));
                        }
                        if let Some(editing) = this.editing.as_mut()
                            && !editing.labels.contains(&label.name)
                        {
                            editing.labels.push(label.name);
                        }
                    }
                    Err(error) => {
                        this.label_error = Some(format!("Couldn't add {name}: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The labels an edit can choose from: the repository's, then any the
    /// item has that the repository list doesn't.
    fn label_choices(&self, item: &Item) -> Vec<Label> {
        let mut choices = match &self.repo_labels {
            Some(RepoLabels::Loaded(labels)) => labels.clone(),
            _ => Vec::new(),
        };
        for label in &item.labels {
            if !choices.iter().any(|c| c.name == label.name) {
                choices.push(label.clone());
            }
        }
        choices
    }

    /// Saves the edited title, description and labels on the provider.
    pub fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.as_ref() else {
            return;
        };
        let number = editing.number;
        let Some(item) = self.items.iter().find(|i| i.number == number).cloned() else {
            return;
        };
        if self.saving_edit.is_some() {
            return;
        }
        let title = editing.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            self.action_error = Some((number, "The title can't be empty.".into()));
            cx.notify();
            return;
        }
        let names: Vec<String> = editing.labels.clone();
        let old: Vec<&str> = item.labels.iter().map(|l| l.name.as_str()).collect();
        let body = editing.body.read(cx).value().trim_end().to_owned();
        let edit = ItemEdit {
            title: (title != item.title).then(|| title.clone()),
            body: (body != item.body.trim_end()).then_some(body),
            labels: (names.iter().map(String::as_str).collect::<Vec<_>>() != old)
                .then(|| names.clone()),
            base: None,
        };
        if edit == ItemEdit::default() {
            self.editing = None;
            cx.notify();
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
        let labels: Vec<Label> = {
            let choices = self.label_choices(&item);
            names
                .iter()
                .map(|name| {
                    choices
                        .iter()
                        .find(|c| &c.name == name)
                        .cloned()
                        .unwrap_or_else(|| Label {
                            name: name.clone(),
                            color: None,
                        })
                })
                .collect()
        };
        let kind = self.item_kind();
        self.saving_edit = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .edit_item(&api, &target.full_name, kind, number, &edit)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving_edit = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            if let Some(title) = edit.title {
                                item.title = title;
                            }
                            if let Some(body) = edit.body {
                                item.body = body;
                            }
                            if edit.labels.is_some() {
                                item.labels = labels;
                            }
                        }
                        if this.editing.as_ref().is_some_and(|e| e.number == number) {
                            this.editing = None;
                        }
                        // A title can make a Gitea pull request a draft,
                        // and GitLab's rules can read it.
                        this.refresh_readiness(number, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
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
    fn load_merge_preview(&mut self, cx: &mut Context<Self>) {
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
    fn can_update_branch(&self) -> bool {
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
    fn can_auto_merge(&self) -> bool {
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

    /// Merges the selected pull request on the provider, with the chosen
    /// method, then reloads the list.
    pub fn merge(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if item.pull.is_none() || item.state != ItemState::Open || self.merging.is_some() {
            return;
        }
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

    /// Whether the selected pull request can be checked out: one from a
    /// fork needs a ref the provider publishes, which Bitbucket has not.
    fn can_check_out(&self, item: &Item) -> bool {
        let (Some(pull), Availability::Ready(target)) = (&item.pull, &self.availability) else {
            return false;
        };
        pull.head_fork.is_none() || target.connected.account.kind != ProviderKind::Bitbucket
    }

    /// Fetches the selected pull request's branch and switches to it. One
    /// from the same repository becomes its own tracking branch; one from a
    /// fork becomes `pr-<number>`.
    /// The branch a merged pull request came from, while it is still on
    /// the remote: the remote, the branch, and whether a local branch of the
    /// same name goes too. The local one goes only when it isn't checked out
    /// and points where the remote one does, so nothing unpushed is lost.
    #[must_use]
    pub fn leftover_branch(&self, item: &Item, cx: &App) -> Option<LeftoverBranch> {
        let pull = item.pull.as_ref()?;
        if item.state != ItemState::Merged || pull.head_fork.is_some() {
            return None;
        }
        let Availability::Ready(target) = &self.availability else {
            return None;
        };
        let snapshot = self.model.read(cx).snapshot()?;
        let remote = snapshot
            .remote_branches
            .iter()
            .find(|b| b.remote == target.remote && b.name == pull.head)?;
        let local = snapshot
            .branches
            .iter()
            .any(|b| b.name == pull.head && !b.is_head && b.oid == remote.oid);
        Some(LeftoverBranch {
            remote: target.remote.clone(),
            branch: pull.head.clone(),
            local,
        })
    }

    /// Deletes the selected merged pull request's branch on the remote, and
    /// here when that loses nothing.
    pub fn delete_merged_branch(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let Some(leftover) = self.leftover_branch(&item, cx) else {
            return;
        };
        let LeftoverBranch {
            remote,
            branch,
            local,
        } = leftover;
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Delete {branch} on {remote}"),
                move |repository, _, _| {
                    repository.delete_remote_branch(&remote, &branch)?;
                    if local {
                        repository.delete_branch(&branch, true)?;
                    }
                    Ok(())
                },
                cx,
            );
        });
    }

    pub fn check_out(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let (Some(pull), Availability::Ready(target)) = (item.pull.clone(), &self.availability)
        else {
            return;
        };
        if !self.can_check_out(&item) {
            return;
        }
        let remote = target.remote.clone();
        let number = item.number;
        let name = format!("Switch to #{number}");
        if pull.head_fork.is_none() {
            let exists = self
                .model
                .read(cx)
                .snapshot()
                .is_some_and(|s| s.branches.iter().any(|b| b.name == pull.head));
            let head = pull.head;
            self.model.update(cx, |model, cx| {
                model.run_network(
                    name,
                    move |repository, progress, cancel| {
                        repository.fetch(Some(&remote), false, Some(progress), Some(cancel))?;
                        if exists {
                            repository.checkout_branch(&head)
                        } else {
                            repository.checkout_remote_branch(&remote, &head, &head)
                        }
                    },
                    cx,
                );
            });
            return;
        }
        let provider = account_provider(&target.connected.account, self.env.client.clone());
        let Some(source) = provider.pull_request_ref(number) else {
            return;
        };
        let local = format!("pr-{number}");
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    repository.fetch_into_branch(
                        &remote,
                        &format!("refs/{source}"),
                        &local,
                        Some(progress),
                        Some(cancel),
                    )
                },
                cx,
            );
        });
    }

    /// Starts work on the selected issue: switches to a branch named after
    /// it, from the hosted remote's default branch, whose description says
    /// the work closes the issue, so its pull request starts with that. A
    /// branch for the issue that exists already is switched to.
    pub fn start_branch(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if item.pull.is_some() {
            return;
        }
        let Availability::Ready(target) = &self.availability else {
            return;
        };
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return;
        };
        let name = issue_branch(item.number, &item.title);
        let exists = snapshot.branches.iter().any(|b| b.name == name);
        // The remote's default branch, as `origin/HEAD` points at it.
        let default = format!("{}/HEAD", target.remote);
        let description = format!("{}\n\nCloses #{}", item.title.trim(), item.number);
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Switch to {name}"),
                move |repository| {
                    if exists {
                        return repository.checkout_branch(&name);
                    }
                    let git = repository.git();
                    let known = git
                        .run(
                            &git.command(["rev-parse", "--verify", "--quiet", &default])
                                .cwd(repository.root()),
                        )
                        .is_ok();
                    let start = known.then_some(default.as_str());
                    repository.create_branch(&name, start, true)?;
                    repository.set_branch_description(&name, &description)
                },
                cx,
            );
        });
    }

    /// Whether the selected pull request's branch is the one checked out
    /// here, so its suggested changes can be applied to the files.
    fn on_pull_branch(&self, cx: &App) -> bool {
        let Some(item) = self.selected() else {
            return false;
        };
        let Some(pull) = &item.pull else {
            return false;
        };
        // A fork's branch is checked out under a name of its own.
        let locals = if pull.head_fork.is_none() {
            vec![pull.head.clone()]
        } else {
            self.fork_branch_names(item)
        };
        self.model.read(cx).snapshot().is_some_and(
            |s| matches!(&s.head, bonsai_git::Head::Branch { name, .. } if locals.contains(name)),
        )
    }

    /// Writes a reviewer's suggested change into the file, checking first
    /// that its lines still read as they did on the reviewed commit.
    pub fn apply_suggestion(&mut self, change: SuggestedChange, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let reviewed = item.pull.as_ref().and_then(|p| p.head_sha.clone());
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Apply suggestion to {}", change.path),
                move |repository| {
                    // The reviewed commit, or HEAD when it hasn't been
                    // fetched: the lines are checked against it either way.
                    let git = repository.git();
                    let revision = reviewed
                        .filter(|sha| {
                            git.run(
                                &git.command([
                                    "rev-parse",
                                    "--verify",
                                    "--quiet",
                                    &format!("{sha}^{{commit}}"),
                                ])
                                .cwd(repository.root()),
                            )
                            .is_ok()
                        })
                        .unwrap_or_else(|| "HEAD".to_owned());
                    repository.apply_suggestion(
                        &revision,
                        &change.path,
                        change.start,
                        change.end,
                        &change.text,
                    )
                },
                cx,
            );
        });
    }

    /// Checks the selected pull request out in a worktree of its own, next
    /// to the repository's folder, and opens it in a tab, leaving the
    /// current branch and its changes alone. One already checked out in a
    /// worktree just opens.
    pub fn check_out_in_worktree(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let (Some(pull), Availability::Ready(target)) = (item.pull.clone(), &self.availability)
        else {
            return;
        };
        if !self.can_check_out(&item) {
            return;
        }
        let number = item.number;
        let remote = target.remote.clone();
        let local = if pull.head_fork.is_none() {
            pull.head.clone()
        } else {
            format!("pr-{number}")
        };
        let source = if pull.head_fork.is_none() {
            format!("refs/heads/{}", pull.head)
        } else {
            let provider = account_provider(&target.connected.account, self.env.client.clone());
            let Some(source) = provider.pull_request_ref(number) else {
                return;
            };
            format!("refs/{source}")
        };
        let model = self.model.read(cx);
        let root = model.repository().root().to_path_buf();
        let Some(snapshot) = model.snapshot() else {
            return;
        };
        if let Some(worktree) = snapshot
            .worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some(local.as_str()))
        {
            if worktree.main {
                // It is this folder's own branch already.
                return;
            }
            cx.emit(HostedEvent::OpenRepository(worktree.path.clone()));
            return;
        }
        let exists = snapshot.branches.iter().any(|b| b.name == local);
        let main = snapshot
            .worktrees
            .iter()
            .find(|w| w.main)
            .map_or(root, |w| w.path.clone());
        let folder = free_folder(&crate::refs::default_worktree_folder(&main, &local));
        let name = SharedString::from(format!("Check out #{number} in a worktree"));
        if let Ok(mut slot) = self.open_after.lock() {
            *slot = Some((name.clone(), folder.clone()));
        }
        let fork = pull.head_fork.is_some();
        self.model.update(cx, |model, cx| {
            model.run_network(
                name.to_string(),
                move |repository, progress, cancel| {
                    let what = if fork || exists {
                        // A fork's head comes in as its own branch; a
                        // branch here already is used as it is.
                        if fork {
                            repository.fetch_to_branch(
                                &remote,
                                &source,
                                &local,
                                Some(progress),
                                Some(cancel),
                            )?;
                        }
                        NewWorktree::Branch(local.clone())
                    } else {
                        repository.fetch(Some(&remote), false, Some(progress), Some(cancel))?;
                        NewWorktree::NewBranch {
                            name: local.clone(),
                            start: Some(format!("{remote}/{local}")),
                        }
                    };
                    repository.add_worktree(&folder, &what)
                },
                cx,
            );
        });
    }

    /// Whether the view has nothing to list until an account is added, so
    /// it can take the whole window for that.
    #[must_use]
    pub fn needs_account(&self) -> bool {
        matches!(self.availability, Availability::NoAccount(_))
    }

    /// Who an item is assigned to, and a menu to change it.
    fn render_assignees(this: &Self, item: &Item, cx: &App) -> Option<AnyElement> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let can_assign = this.can_assign();
        if item.assignees.is_empty() && !can_assign {
            return None;
        }
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child("Assignees"));
        if item.assignees.is_empty() {
            row = row.child(
                div()
                    .italic()
                    .text_color(c.muted_foreground)
                    .child("No one"),
            );
        }
        for (i, name) in item.assignees.iter().enumerate() {
            row = row.child(this.person_tag(("hosted.assignee", i), name));
        }
        if this.assigning == Some(item.number) {
            row = row.child(div().text_color(c.muted_foreground).child("Saving…"));
        } else if can_assign {
            let style = theme.clone();
            row = row.child(
                Menu::new(&this.assignees_menu, "Change assignees")
                    .trigger_style_with(move |button| {
                        style_button(
                            button,
                            false,
                            ButtonVariant::Ghost,
                            ButtonSize::IconSm,
                            &style,
                        )
                    })
                    .trigger(
                        lucide(LucideIcon::UserCog)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    ),
            );
        }
        Some(row.into_any_element())
    }

    /// The milestone an item is in, and a menu to change it.
    fn render_milestone(this: &Self, item: &Item, cx: &App) -> Option<AnyElement> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let can_set = this.can_set_milestone();
        if item.milestone.is_none() && !can_set {
            return None;
        }
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child("Milestone"));
        match &item.milestone {
            Some(milestone) => {
                row = row.child(
                    Tag::new("hosted.milestone", milestone.title.clone())
                        .icon(LucideIcon::Milestone),
                );
                if let Some(due) = &milestone.due_on {
                    row = row.child(div().text_color(c.muted_foreground).child(due_text(due)));
                }
            }
            None => {
                row = row.child(div().italic().text_color(c.muted_foreground).child("None"));
            }
        }
        if this.setting_milestone == Some(item.number) {
            row = row.child(div().text_color(c.muted_foreground).child("Saving…"));
        } else if can_set {
            let style = theme.clone();
            row = row.child(
                Menu::new(&this.milestone_menu, "Change milestone")
                    .trigger_style_with(move |button| {
                        style_button(
                            button,
                            false,
                            ButtonVariant::Ghost,
                            ButtonSize::IconSm,
                            &style,
                        )
                    })
                    .trigger(
                        lucide(LucideIcon::Milestone)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    ),
            );
        }
        Some(row.into_any_element())
    }

    /// The title input, label chips and Save and Cancel, in place of the
    /// title while an item is edited.
    fn render_editor(
        view: &Entity<Self>,
        this: &Self,
        editing: &Editing,
        item: &Item,
        cx: &App,
    ) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let saving = this.saving_edit == Some(item.number);
        let mut column = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                Input::new(&editing.title)
                    .aria_label("Title")
                    .disabled(saving),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(c.muted_foreground)
                            .child("Description"),
                    )
                    .child(Textarea::new(&editing.body).aria_label("Description")),
            );
        if this.supports_labels() {
            let mut chips = div().flex().flex_wrap().gap(px(6.));
            for (i, label) in this.label_choices(item).into_iter().enumerate() {
                let chosen = editing.labels.contains(&label.name);
                let dot = label_color(&label).unwrap_or(c.muted_foreground);
                let toggle = view.clone();
                let name = label.name.clone();
                chips = chips.child(
                    div()
                        .id(("hosted.edit-label", i))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(999.))
                        .border_1()
                        .text_xs()
                        .cursor_pointer()
                        .when(chosen, |this| {
                            this.border_color(c.primary)
                                .bg(c.primary.opacity(0.12))
                                .text_color(c.foreground)
                        })
                        .when(!chosen, |this| {
                            this.border_color(c.border)
                                .text_color(c.muted_foreground)
                                .hover(|this| this.bg(c.muted))
                        })
                        .child(
                            lucide(if chosen {
                                LucideIcon::Check
                            } else {
                                LucideIcon::Plus
                            })
                            .size(px(11.))
                            .text_color(if chosen {
                                c.primary
                            } else {
                                c.muted_foreground
                            }),
                        )
                        .child(div().size(px(8.)).rounded(px(999.)).bg(dot))
                        .child(label.name)
                        .when(!saving, |this| {
                            this.on_click(move |_, _, cx| {
                                toggle.update(cx, |this, cx| this.toggle_edit_label(&name, cx));
                            })
                        }),
                );
            }
            let status = match &this.repo_labels {
                Some(RepoLabels::Loading) => {
                    Some(("Loading labels…".to_owned(), c.muted_foreground))
                }
                Some(RepoLabels::Failed(error)) => {
                    Some((format!("Couldn't load labels: {error}"), c.destructive))
                }
                Some(RepoLabels::Loaded(labels)) if labels.is_empty() && item.labels.is_empty() => {
                    Some((
                        "This repository has no labels.".to_owned(),
                        c.muted_foreground,
                    ))
                }
                _ => None,
            };
            let status = this
                .label_error
                .as_ref()
                .map(|error| (error.to_string(), c.destructive))
                .or(status);
            let creator = this.can_create_labels().then(|| {
                let creating = this.creating_label.is_some();
                let empty = editing.new_label.read(cx).value().trim().is_empty();
                let create = view.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div().w(px(200.)).child(
                            Input::new(&editing.new_label)
                                .aria_label("New label")
                                .disabled(saving || creating),
                        ),
                    )
                    .child(
                        Button::new("hosted.create-label")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Plus)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label(if creating { "Adding…" } else { "Add Label" })
                            .disabled(saving || creating || empty)
                            .on_click(move |_, window, cx| {
                                create.update(cx, |this, cx| this.create_label(window, cx));
                            }),
                    )
            });
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(c.muted_foreground)
                            .child("Labels"),
                    )
                    .child(chips)
                    .children(creator)
                    .when_some(status, |this, (text, color)| {
                        this.child(div().text_xs().text_color(color).child(text))
                    }),
            );
        }
        let save = view.clone();
        let cancel = view.clone();
        let empty = editing.title.read(cx).value().trim().is_empty();
        column
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        Button::new("hosted.edit-save")
                            .variant(ButtonVariant::Default)
                            .size(ButtonSize::Sm)
                            .label(if saving { "Saving…" } else { "Save" })
                            .disabled(saving || empty)
                            .on_click(move |_, _, cx| save.update(cx, Self::save_edit)),
                    )
                    .child(
                        Button::new("hosted.edit-cancel")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label("Cancel")
                            .disabled(saving)
                            .on_click(move |_, _, cx| cancel.update(cx, Self::cancel_edit)),
                    ),
            )
            .into_any_element()
    }

    /// A pull request's commits, oldest first. A commit the repository has
    /// opens in History; one it doesn't opens on the host.
    fn render_commits(view: &Entity<Self>, number: u64, cx: &App) -> AnyElement {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let this = view.read(cx);
        let commits = match this.commits(number) {
            None | Some(Commits::Loading) => {
                return div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Loading commits…")
                    .into_any_element();
            }
            Some(Commits::Failed(error)) => {
                return div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element();
            }
            Some(Commits::Loaded(commits)) if commits.is_empty() => {
                return div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No commits.")
                    .into_any_element();
            }
            Some(Commits::Loaded(commits)) => commits,
        };
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(c.border)
            .flex_shrink_0()
            .overflow_hidden();
        for (i, commit) in commits.iter().enumerate() {
            let short: String = commit.sha.chars().take(7).collect();
            let meta = if commit.created_at.is_empty() {
                commit.author.clone()
            } else {
                format!("{} · {}", commit.author, when(&commit.created_at))
            };
            let on_open = view.clone();
            let target = commit.clone();
            list = list.child(
                div()
                    .id(("hosted.commit", i))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(8.))
                    .when(i > 0, |row| row.border_t_1().border_color(c.border))
                    .cursor_pointer()
                    .hover(|row| row.bg(c.accent))
                    .on_click(move |_, _, cx| {
                        on_open.update(cx, |this, cx| this.open_commit(&target, cx));
                    })
                    .child(
                        lucide(LucideIcon::GitCommitHorizontal)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(commit.title.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .truncate()
                                    .child(meta),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(theme.fonts.mono.clone())
                            .text_color(c.muted_foreground)
                            .child(short),
                    ),
            );
        }
        list.into_any_element()
    }

    fn render_files(view: &Entity<Self>, number: u64, cx: &App) -> AnyElement {
        let this = view.read(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let files = match this.files(number) {
            None | Some(Files::Loading) => {
                return div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Loading files…")
                    .into_any_element();
            }
            Some(Files::Failed(error)) => {
                return div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element();
            }
            Some(Files::Loaded(files)) => files,
        };
        let worked_out;
        let facts = match this.file_facts.get(&number) {
            Some(facts) if facts.len() == files.len() => facts.as_slice(),
            _ => {
                worked_out = files.iter().map(FileFacts::new).collect::<Vec<_>>();
                worked_out.as_slice()
            }
        };
        let key = this.viewed_key(number);
        let is_viewed = |(file, facts): (&ChangedFile, &FileFacts)| {
            key.as_ref().is_some_and(|key| {
                this.progress
                    .is_viewed_at(key, number, &file.path, &facts.mark)
            })
        };
        let mut comments_by_path: std::collections::HashMap<&str, Vec<&LineComment>> =
            std::collections::HashMap::new();
        for comment in this.line_comments(number) {
            comments_by_path
                .entry(comment.path.as_str())
                .or_default()
                .push(comment);
        }
        let release = view.clone();
        let release_out = view.clone();
        let mut list = div()
            .id("hosted.files")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                release.update(cx, |this, cx| {
                    if this.picking_lines {
                        this.picking_lines = false;
                        cx.notify();
                    }
                });
            })
            // A drag let go of outside the files ends the picking too, or
            // the comment box would stay hidden.
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                release_out.update(cx, |this, cx| {
                    if this.picking_lines {
                        this.picking_lines = false;
                        cx.notify();
                    }
                });
            })
            // Where the menu a right click on diff lines opens is drawn.
            .child(
                div()
                    .absolute()
                    .size_0()
                    .child(Menu::new(&this.line_menu, "Line actions").context_area(div())),
            )
            .children(Self::render_review_bar(view, number, &theme, cx));
        let viewed_count = files
            .iter()
            .zip(facts)
            .filter(|pair| is_viewed(*pair))
            .count();
        if !files.is_empty() {
            list = list.child(crate::review_progress::render_summary(
                view,
                number,
                viewed_count,
                files.len(),
                cx,
            ));
        }
        for (i, (file, facts)) in files.iter().zip(facts).enumerate() {
            let viewed = is_viewed((file, facts));
            let changed_since = !viewed
                && key.as_ref().is_some_and(|key| {
                    this.progress
                        .changed_since_viewed_at(key, number, &file.path, &facts.mark)
                });
            let mark = view.clone();
            let marked = file.path.clone();
            let shown_path = match &file.old_path {
                Some(old) => format!("{old} → {}", file.path),
                None => file.path.clone(),
            };
            let header = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .bg(c.muted)
                .text_xs()
                .child(
                    lucide(file_icon(file.change))
                        .size(px(14.))
                        .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.fonts.mono.clone())
                        .child(shown_path),
                )
                .when_some(this.file_owners(&file.path), |header, owners| {
                    header.child(
                        div()
                            .id(("hosted.file-owners", i))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .max_w(px(180.))
                            .overflow_hidden()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::ShieldCheck)
                                    .size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(c.muted_foreground),
                            )
                            .child(div().truncate().child(owners.clone()))
                            .tooltip(move |_, cx| {
                                crate::ui::tooltip::text_tooltip(
                                    format!("Code owners: {owners}").into(),
                                    cx,
                                )
                            }),
                    )
                })
                .when(changed_since, |header| {
                    header.child(
                        div()
                            .text_color(c.warning)
                            .child("Changed since you viewed it"),
                    )
                })
                .child(
                    div()
                        .text_color(c.success)
                        .child(format!("+{}", file.additions)),
                )
                .child(
                    div()
                        .text_color(c.destructive)
                        .child(format!("−{}", file.deletions)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .pl(px(6.))
                        .child(
                            Checkbox::new(("hosted.viewed", i))
                                .checked(viewed)
                                .aria_label("Viewed")
                                .on_change(move |checked: &bool, _, cx| {
                                    let checked = *checked;
                                    mark.update(cx, |this, cx| {
                                        let Some(Files::Loaded(files)) = this.files(number) else {
                                            return;
                                        };
                                        let Some(file) =
                                            files.get(i).filter(|f| f.path == marked).cloned()
                                        else {
                                            return;
                                        };
                                        this.set_viewed(number, &file, checked, cx);
                                    });
                                }),
                        )
                        .child("Viewed"),
                );
            if viewed {
                list = list.child(
                    div()
                        .id(("hosted.file", i))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.border)
                        .overflow_hidden()
                        .opacity(0.7)
                        .child(header),
                );
                continue;
            }
            let comments = comments_by_path
                .get(file.path.as_str())
                .cloned()
                .unwrap_or_default();
            let mut placed = vec![false; comments.len()];
            let body = match &file.patch {
                Some(patch) => {
                    let mut lines = div()
                        .flex()
                        .flex_col()
                        .py(px(4.))
                        .font_family(theme.fonts.mono.clone())
                        .text_xs();
                    let total = facts.lines;
                    let numbers = facts.numbers.iter().copied();
                    let picked = this.selected_rows(number, &file.path);
                    let rows = patch.lines().zip(numbers).take(PATCH_LINES).enumerate();
                    for (row, (line, (old, new))) in rows {
                        // Hunk headers read as noise: like History's diff,
                        // a hairline between hunks stands in for them.
                        if line.starts_with("@@") {
                            if row > 0 {
                                lines =
                                    lines.child(div().my(px(4.)).h(px(1.)).w_full().bg(c.border));
                            }
                            continue;
                        }
                        let mut here = Vec::new();
                        for (k, comment) in comments.iter().enumerate() {
                            let matches = match (comment.line, comment.old_line) {
                                (Some(n), _) => new == Some(n) && !line.starts_with('-'),
                                (None, Some(n)) => old == Some(n) && line.starts_with('-'),
                                (None, None) => false,
                            };
                            if matches && !placed[k] {
                                placed[k] = true;
                                here.push(*comment);
                            }
                        }
                        let commentable = old.is_some() || new.is_some();
                        let open_here = this.line_target.as_ref().is_some_and(|(n, t)| {
                            *n == number
                                && t.path == file.path
                                && (t.old_line, t.new_line) == (old, new)
                        });
                        let is_picked = picked.is_some_and(|(a, b)| (a..=b).contains(&row));
                        let row_element = div()
                            .id(SharedString::from(format!(
                                "hosted.line.{i}.{}.{}",
                                old.unwrap_or(0),
                                new.unwrap_or(0)
                            )))
                            .px(px(10.))
                            .whitespace_nowrap()
                            .when(commentable, |element| {
                                Self::pickable_line(element, view, &file.path, row, picked, &theme)
                            });
                        let (bar, row) = if is_picked {
                            (
                                None,
                                row_element.bg(gpui_kit::Hsla::from(c.primary).opacity(0.24)),
                            )
                        } else if line.starts_with('+') {
                            (
                                Some(c.success),
                                row_element.bg(gpui_kit::Hsla::from(c.success).opacity(0.12)),
                            )
                        } else if line.starts_with('-') {
                            (
                                Some(c.destructive),
                                row_element.bg(gpui_kit::Hsla::from(c.destructive).opacity(0.12)),
                            )
                        } else {
                            (None, row_element)
                        };
                        // The leading +, - or space is the bar's job now.
                        let text = line_text(line);
                        let line_number = |n: Option<u32>| {
                            div()
                                .w(px(36.))
                                .flex_shrink_0()
                                .pr(px(6.))
                                .flex()
                                .justify_end()
                                .text_color(c.muted_foreground)
                                .child(n.map_or_else(String::new, |n| n.to_string()))
                        };
                        lines = lines.child(
                            row.flex()
                                .child(line_number(old))
                                .child(line_number(new))
                                .child(
                                    div()
                                        .w(px(3.))
                                        .flex_shrink_0()
                                        .mr(px(8.))
                                        .when_some(bar, gpui_kit::Styled::bg),
                                )
                                .child(if text.is_empty() {
                                    " ".to_owned()
                                } else {
                                    text.to_owned()
                                }),
                        );
                        lines = lines.children(Self::render_threads(view, &here, &theme, cx));
                        if old.is_some() || new.is_some() {
                            lines = lines.children(Self::render_drafts(
                                view,
                                number,
                                &file.path,
                                (old, new),
                                &theme,
                                cx,
                            ));
                        }
                        // While lines are being picked the box waits, so
                        // the lines under the pointer stay put.
                        if open_here && !this.picking_lines {
                            lines = lines.children(Self::render_line_composer(view, &theme, cx));
                        }
                    }
                    if total > PATCH_LINES {
                        lines = lines.child(
                            div()
                                .px(px(10.))
                                .py(px(4.))
                                .text_color(c.muted_foreground)
                                .child(format!(
                                    "{} more lines. Open in Browser to see them.",
                                    total - PATCH_LINES
                                )),
                        );
                    }
                    lines.into_any_element()
                }
                None => div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child("No diff here. Open in Browser to see this file.")
                    .into_any_element(),
            };
            let unplaced: Vec<&LineComment> = comments
                .iter()
                .zip(&placed)
                .filter(|(_, placed)| !**placed)
                .map(|(c, _)| *c)
                .collect();
            let leftovers = (!unplaced.is_empty()).then(|| {
                let mut rest = div()
                    .flex()
                    .flex_col()
                    .py(px(4.))
                    .border_t_1()
                    .border_color(c.border);
                rest = rest.children(Self::render_threads(view, &unplaced, &theme, cx));
                rest
            });
            list = list.child(
                div()
                    .id(("hosted.file", i))
                    .flex()
                    .flex_col()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .overflow_hidden()
                    .child(header)
                    .child(body)
                    .children(leftovers),
            );
        }
        if files.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No changed files."),
            );
        }
        list.into_any_element()
    }
}

impl HostedView {
    /// Lets the pointer pick a diff line to comment on: a press picks it,
    /// Shift or dragging picks the lines from the first one to it, and a
    /// right click offers to comment on them.
    fn pickable_line(
        element: gpui_kit::Stateful<gpui_kit::Div>,
        view: &Entity<Self>,
        path: &str,
        row: usize,
        picked: Option<(usize, usize)>,
        theme: &UiTheme,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let c = &theme.colors;
        let (press, drag, release, menu) = (view.clone(), view.clone(), view.clone(), view.clone());
        let (press_path, drag_path, menu_path) =
            (path.to_owned(), path.to_owned(), path.to_owned());
        let is_picked = picked.is_some_and(|(a, b)| (a..=b).contains(&row));
        element
            .cursor_pointer()
            .when(!is_picked, |element| {
                element.hover(|element| element.bg(gpui_kit::Hsla::from(c.primary).opacity(0.08)))
            })
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let extend = event.modifiers.shift;
                press.update(cx, |this, cx| {
                    this.picking_lines = true;
                    this.pick_line(&press_path, row, extend, cx);
                });
            })
            .on_mouse_move(move |event, _, cx| {
                // A drag stays in the file it started in.
                let picking = event.pressed_button == Some(MouseButton::Left) && {
                    let this = drag.read(cx);
                    this.picking_lines
                        && this
                            .line_selection
                            .as_ref()
                            .is_some_and(|s| s.path == drag_path)
                };
                if picking {
                    drag.update(cx, |this, cx| this.pick_line(&drag_path, row, true, cx));
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                release.update(cx, |this, cx| {
                    this.picking_lines = false;
                    cx.notify();
                });
            })
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                let position = event.position;
                menu.update(cx, |this, cx| {
                    // A right click outside the picked lines picks its own.
                    if !is_picked {
                        this.pick_line(&menu_path, row, false, cx);
                    }
                    this.update_line_menu(cx);
                    this.line_menu
                        .update(cx, |menu, cx| menu.open_at(Some(position), window, cx));
                });
                cx.stop_propagation();
            })
    }

    /// Line comments grouped by thread, each with Reply, or the reply box
    /// when it is open.
    fn render_threads(
        view: &Entity<Self>,
        comments: &[&LineComment],
        theme: &UiTheme,
        cx: &App,
    ) -> Vec<AnyElement> {
        let this = view.read(cx);
        let mut threads: Vec<&str> = Vec::new();
        for comment in comments {
            if !threads.contains(&comment.thread.as_str()) {
                threads.push(&comment.thread);
            }
        }
        let mut out = Vec::new();
        for thread in threads {
            let in_thread: Vec<&&LineComment> =
                comments.iter().filter(|c| c.thread == thread).collect();
            let resolved = in_thread.first().is_some_and(|c| c.resolved);
            let expanded = !resolved || this.expanded_threads.contains(thread);
            let resolving = this.resolving.as_deref() == Some(thread);
            let c = &theme.colors;
            if resolved {
                let toggle = view.clone();
                let id = thread.to_owned();
                out.push(
                    div()
                        .id(SharedString::from(format!("hosted.thread.{thread}")))
                        .mx(px(10.))
                        .my(px(4.))
                        .px(px(10.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.background)
                        .font_family(theme.fonts.body.clone())
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, |this, cx| this.toggle_thread_expanded(&id, cx));
                        })
                        .child(
                            lucide(LucideIcon::CircleCheck)
                                .size(px(14.))
                                .text_color(c.success),
                        )
                        .child(div().flex_1().child(format!(
                            "Resolved · {} by {}",
                            match in_thread.len() {
                                1 => "1 comment".to_owned(),
                                n => format!("{n} comments"),
                            },
                            in_thread[0].comment.author.name()
                        )))
                        .child(if expanded { "Hide" } else { "Show" })
                        .into_any_element(),
                );
            }
            if !expanded {
                continue;
            }
            for comment in &in_thread {
                let number = this.selected.unwrap_or_default();
                let state = CommentState::of(this, number, &comment.comment.id);
                let extras = LineCardExtras {
                    actions: (state.idle() && this.can_edit_line_comment(comment)).then(|| {
                        Self::comment_actions(
                            view,
                            &format!("hosted.line-comment.{}", comment.comment.id),
                            &comment.comment.id,
                            cx,
                        )
                    }),
                    editor: state
                        .editing
                        .as_ref()
                        .map(|editor| Self::comment_editor(view, editor, state.saving, cx)),
                    confirm: state
                        .confirming
                        .then(|| Self::delete_confirm(view, state.saving)),
                };
                out.push(line_comment_card(comment, theme, extras).into_any_element());
            }
            let open = this.reply_thread.as_ref().is_some_and(|(_, t)| t == thread);
            if open {
                if let Some(composer) = Self::render_line_composer(view, theme, cx) {
                    out.push(composer.into_any_element());
                }
            } else {
                let reply = view.clone();
                let resolve = view.clone();
                let id = thread.to_owned();
                let resolve_id = thread.to_owned();
                // The latest suggested change in the thread, when the pull
                // request's branch is the one checked out here.
                let apply = in_thread
                    .iter()
                    .rev()
                    .find_map(|c| suggested_change(c))
                    .filter(|_| this.on_pull_branch(cx));
                let apply_view = view.clone();
                out.push(
                    div()
                        .flex()
                        .gap(px(4.))
                        .px(px(10.))
                        .pb(px(6.))
                        .font_family(theme.fonts.body.clone())
                        .child(
                            Button::new(SharedString::from(format!("hosted.reply.{thread}")))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Reply")
                                .on_click(move |_, _, cx| {
                                    let id = id.clone();
                                    reply.update(cx, |this, cx| {
                                        this.set_reply_thread(Some(id), cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new(SharedString::from(format!("hosted.resolve.{thread}")))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label(match (resolved, resolving) {
                                    (_, true) => "Saving…",
                                    (true, false) => "Unresolve",
                                    (false, false) => "Resolve",
                                })
                                .disabled(resolving)
                                .on_click(move |_, _, cx| {
                                    resolve.update(cx, |this, cx| {
                                        this.toggle_thread_resolved(&resolve_id, cx);
                                    });
                                }),
                        )
                        .when_some(apply, |row, change| {
                            row.child(
                                Button::new(SharedString::from(format!(
                                    "hosted.apply-suggestion.{thread}"
                                )))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Apply Suggestion")
                                .on_click(move |_, _, cx| {
                                    let change = change.clone();
                                    apply_view.update(cx, |this, cx| {
                                        this.apply_suggestion(change, cx);
                                    });
                                }),
                            )
                        })
                        .into_any_element(),
                );
            }
        }
        out
    }

    /// The line comments held back for a review on one line of a diff.
    fn render_drafts(
        view: &Entity<Self>,
        number: u64,
        path: &str,
        (old, new): (Option<u32>, Option<u32>),
        theme: &UiTheme,
        cx: &App,
    ) -> Vec<AnyElement> {
        let c = &theme.colors;
        let this = view.read(cx);
        this.drafts(number)
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                let target = &d.draft.target;
                target.path == path && target.old_line == old && target.new_line == new
            })
            .map(|(index, held)| {
                let stale = this.is_stale_draft(number, held);
                let draft = &held.draft;
                let remove = view.clone();
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .font_family(theme.fonts.body.clone())
                    .whitespace_normal()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(gpui_kit::Hsla::from(c.warning).opacity(0.6))
                            .bg(c.background)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_xs()
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .rounded(px(4.))
                                            .bg(gpui_kit::Hsla::from(c.warning).opacity(0.15))
                                            .text_color(c.warning)
                                            .child(if stale { "Older commit" } else { "Pending" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_color(c.muted_foreground)
                                            .child(draft_note(&draft.target, stale)),
                                    )
                                    .child(
                                        Button::new(("hosted.draft.remove", index))
                                            .variant(ButtonVariant::Ghost)
                                            .size(ButtonSize::IconSm)
                                            .aria_label("Remove from review")
                                            .child(
                                                lucide(LucideIcon::X)
                                                    .size(px(13.))
                                                    .text_color(c.muted_foreground),
                                            )
                                            .on_click(move |_, _, cx| {
                                                remove.update(cx, |this, cx| {
                                                    this.remove_draft(number, index, cx);
                                                });
                                            }),
                                    ),
                            )
                            .child(div().text_sm().child(draft.body.clone())),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The review being written: how many line comments wait in it, and
    /// buttons to send them or drop them.
    fn render_review_bar(
        view: &Entity<Self>,
        number: u64,
        theme: &UiTheme,
        cx: &App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        let held = this.drafts(number);
        if held.is_empty() {
            return None;
        }
        let count = this.current_drafts(number).len();
        let stale: Vec<(usize, HeldComment)> = held
            .iter()
            .enumerate()
            .filter(|(_, d)| this.is_stale_draft(number, d))
            .map(|(i, d)| (i, d.clone()))
            .collect();
        let c = &theme.colors;
        let reviewing = this.reviewing == Some(number);
        let discard = view.clone();
        let submit = view.clone();
        let summary = match (count, stale.len()) {
            (0, 1) => "1 comment written on an older commit".to_owned(),
            (0, n) => format!("{n} comments written on an older commit"),
            (1, _) => "1 comment waits in your review".to_owned(),
            (n, _) => format!("{n} comments wait in your review"),
        };
        let bar = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                lucide(LucideIcon::MessageSquareMore)
                    .size(px(14.))
                    .text_color(c.warning),
            )
            .child(div().flex_1().text_sm().child(summary))
            .child(
                Button::new("hosted.review.discard")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .label("Discard")
                    .disabled(reviewing)
                    .on_click(move |_, _, cx| {
                        discard.update(cx, |this, cx| this.discard_drafts(number, cx));
                    }),
            )
            .when(count > 0, |bar| {
                bar.child(
                    Button::new("hosted.review.submit")
                        .size(ButtonSize::Sm)
                        .label(if reviewing {
                            "Sending…"
                        } else {
                            "Send Comments"
                        })
                        .disabled(reviewing)
                        .on_click(move |_, window, cx| {
                            submit.update(cx, |this, cx| this.submit_review(None, window, cx));
                        }),
                )
            });
        // Their lines may be gone from the diff, so they're listed here too,
        // to read and remove.
        let older = (!stale.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .pl(px(22.))
                .child(div().text_xs().text_color(c.muted_foreground).child(
                    "Written on an older commit, so not sent: the lines may have changed. \
                     Write them again on the current lines, or remove them.",
                ))
                .children(stale.into_iter().map(|(index, held)| {
                    let remove = view.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .child(
                            div()
                                .flex_none()
                                .text_color(c.muted_foreground)
                                .child(format!(
                                    "{} {}",
                                    held.draft.target.path,
                                    target_lines_text(&held.draft.target)
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(held.draft.body.lines().next().unwrap_or("").to_owned()),
                        )
                        .child(
                            Button::new(("hosted.review.stale.remove", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::IconSm)
                                .aria_label("Remove from review")
                                .disabled(reviewing)
                                .child(
                                    lucide(LucideIcon::X)
                                        .size(px(13.))
                                        .text_color(c.muted_foreground),
                                )
                                .on_click(move |_, _, cx| {
                                    remove.update(cx, |this, cx| {
                                        this.remove_draft(number, index, cx);
                                    });
                                }),
                        )
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(gpui_kit::Hsla::from(c.warning).opacity(0.6))
                .bg(gpui_kit::Hsla::from(c.warning).opacity(0.08))
                .child(bar)
                .children(older)
                .into_any_element(),
        )
    }

    fn render_line_composer(
        view: &Entity<Self>,
        theme: &UiTheme,
        cx: &App,
    ) -> Option<impl IntoElement> {
        let this = view.read(cx);
        let composer = this.line_composer.clone()?;
        let empty = composer.read(cx).value().trim().is_empty();
        let posting = this.posting_line.is_some();
        let replying = this.reply_thread.is_some();
        let error = this
            .line_target
            .as_ref()
            .map(|(n, _)| *n)
            .or(this.reply_thread.as_ref().map(|(n, _)| *n))
            .and_then(|n| this.action_error.as_ref().filter(|(e, _)| *e == n))
            .map(|(_, e)| e.clone());
        let c = &theme.colors;
        let cancel = view.clone();
        let send = view.clone();
        let hold = view.clone();
        let suggest = view.clone();
        let can_suggest = !replying && this.can_suggest() && this.target_lines_text().is_some();
        // Which lines a comment on several is for.
        let range = this
            .line_target
            .as_ref()
            .filter(|(_, t)| !replying && t.start.is_some())
            .map(|(_, t)| format!("Comment on {}", target_lines_text(t)));
        Some(
            div()
                .px(px(10.))
                .py(px(6.))
                .font_family(theme.fonts.body.clone())
                .whitespace_normal()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .p(px(8.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.background)
                        .when_some(range, |this, range| {
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(
                                        lucide(LucideIcon::Rows3)
                                            .size(px(13.))
                                            .text_color(c.muted_foreground),
                                    )
                                    .child(range),
                            )
                        })
                        .child(Textarea::new(&composer).aria_label("Line comment"))
                        .when_some(error, |this, error| {
                            this.child(div().text_xs().text_color(c.destructive).child(error))
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .when(can_suggest, |row| {
                                    row.child(
                                        Button::new("hosted.line-comment.suggest")
                                            .variant(ButtonVariant::Ghost)
                                            .size(ButtonSize::Sm)
                                            .child(
                                                lucide(LucideIcon::FilePenLine)
                                                    .size(px(14.))
                                                    .text_color(c.muted_foreground),
                                            )
                                            .label("Suggest")
                                            .on_click(move |_, window, cx| {
                                                suggest.update(cx, |this, cx| {
                                                    this.insert_suggestion(window, cx);
                                                });
                                            }),
                                    )
                                    .child(div().flex_1())
                                })
                                .child(
                                    Button::new("hosted.line-comment.cancel")
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .label("Cancel")
                                        .on_click(move |_, _, cx| {
                                            cancel.update(cx, |this, cx| {
                                                this.set_line_target(None, cx);
                                            });
                                        }),
                                )
                                .when(!replying, |row| {
                                    row.child(
                                        Button::new("hosted.line-comment.draft")
                                            .variant(ButtonVariant::Outline)
                                            .size(ButtonSize::Sm)
                                            .label("Add to Review")
                                            .disabled(empty || posting)
                                            .on_click(move |_, window, cx| {
                                                hold.update(cx, |this, cx| {
                                                    this.add_to_review(window, cx);
                                                });
                                            }),
                                    )
                                })
                                .child(
                                    Button::new("hosted.line-comment.send")
                                        .size(ButtonSize::Sm)
                                        .label(match (posting, replying) {
                                            (true, _) => "Sending…",
                                            (false, true) => "Reply",
                                            (false, false) => "Comment Now",
                                        })
                                        .disabled(empty || posting)
                                        .on_click(move |_, window, cx| {
                                            send.update(cx, |this, cx| {
                                                if replying {
                                                    this.send_reply(window, cx);
                                                } else {
                                                    this.send_line_comment(window, cx);
                                                }
                                            });
                                        }),
                                ),
                        ),
                ),
        )
    }
}

/// One line comment, under its line or after the file's diff.
/// What a line comment card shows beyond the comment: Edit and Delete on
/// the account's own, its editor while it is edited, and the question
/// before it is deleted.
struct LineCardExtras {
    actions: Option<AnyElement>,
    editor: Option<AnyElement>,
    confirm: Option<AnyElement>,
}

fn line_comment_card(
    comment: &LineComment,
    theme: &UiTheme,
    extras: LineCardExtras,
) -> impl IntoElement {
    let c = &theme.colors;
    let LineCardExtras {
        actions,
        editor,
        confirm,
    } = extras;
    let confirming = confirm.is_some();
    let line = comment_lines_text(comment);
    div().px(px(10.)).py(px(6.)).child(
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(if confirming { c.destructive } else { c.border })
            .bg(c.background)
            .font_family(theme.fonts.body.clone())
            .whitespace_normal()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(comment.comment.author.name().to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(c.muted_foreground)
                            .child(format!("{} · {line}", when(&comment.comment.created_at))),
                    )
                    .children(actions),
            )
            .map(
                |card| match (editor, split_suggestion(&comment.comment.body)) {
                    (Some(editor), _) => card.child(editor),
                    (None, None) => card.child(div().text_sm().child(comment.comment.body.clone())),
                    (None, Some((before, code, after))) => card
                        .when(!before.is_empty(), |card| {
                            card.child(div().text_sm().child(before))
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(c.border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .px(px(8.))
                                        .py(px(4.))
                                        .bg(c.muted)
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child("Suggested change"),
                                )
                                .child(
                                    div()
                                        .px(px(8.))
                                        .py(px(6.))
                                        .bg(gpui_kit::Hsla::from(c.success).opacity(0.12))
                                        .font_family(theme.fonts.mono.clone())
                                        .text_sm()
                                        .whitespace_nowrap()
                                        .flex()
                                        .flex_col()
                                        .children(code.lines().map(|l| {
                                            div().child(if l.is_empty() {
                                                " ".to_owned()
                                            } else {
                                                l.to_owned()
                                            })
                                        }))
                                        .when(code.is_empty(), |box_| {
                                            box_.text_color(c.muted_foreground)
                                                .child("Remove these lines")
                                        }),
                                ),
                        )
                        .when(!after.is_empty(), |card| {
                            card.child(div().text_sm().child(after))
                        }),
                },
            )
            .children(confirm),
    )
}

/// A branch name for work on an issue, such as `42-crash-on-empty-repo`:
/// its number, then its title's first few words in lowercase.
fn issue_branch(number: u64, title: &str) -> String {
    let number = number.to_string();
    let words = crate::refs::branch_name_from_title(title, 48 - number.len());
    if words.is_empty() {
        number
    } else {
        format!("{number}-{words}")
    }
}

/// `folder`, or the first of `folder-2`, `folder-3`… that doesn't exist yet.
fn free_folder(folder: &std::path::Path) -> PathBuf {
    if !folder.exists() {
        return folder.to_path_buf();
    }
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    (2..1000)
        .map(|n| folder.with_file_name(format!("{name}-{n}")))
        .find(|candidate| !candidate.exists())
        .unwrap_or_else(|| folder.to_path_buf())
}

/// Why a pull request can't merge cleanly: the files that conflict with
/// its base.
fn conflict_note(conflicts: &[String], base: &str) -> String {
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
fn behind_note(behind: u32, base: &str) -> String {
    let commits = if behind == 1 { "commit" } else { "commits" };
    format!("This branch is {behind} {commits} behind {base}.")
}

/// A hosting service's name for its host, such as GitHub for github.com.
pub(crate) fn host_name(host: &str) -> String {
    match host {
        "github.com" => "GitHub".to_owned(),
        "gitlab.com" => "GitLab".to_owned(),
        "bitbucket.org" => "Bitbucket".to_owned(),
        "codeberg.org" => "Codeberg".to_owned(),
        "dev.azure.com" => "Azure DevOps".to_owned(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_remotes(remotes: &[(&str, &str)]) -> Snapshot {
        Snapshot {
            head: bonsai_git::Head::Detached {
                oid: bonsai_git::Oid::new("a".repeat(40)),
            },
            changes: Vec::new(),
            branches: Vec::new(),
            remote_branches: Vec::new(),
            tags: Vec::new(),
            remotes: remotes
                .iter()
                .map(|(name, url)| bonsai_git::Remote {
                    name: (*name).into(),
                    fetch_url: Some((*url).into()),
                    push_url: None,
                })
                .collect(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            operation: None,
            descriptions: std::collections::BTreeMap::new(),
            hidden: Vec::new(),
            skipped: Vec::new(),
        }
    }

    fn azure(host: &str, api_url: &str) -> Connected {
        Connected {
            account: bonsai_providers::Account {
                kind: ProviderKind::AzureDevOps,
                host: host.into(),
                api_url: api_url.into(),
                username: "ada".into(),
                display_name: None,
                avatar_url: None,
            },
            method: crate::accounts::SignInMethod::Token,
        }
    }

    #[test]
    fn reads_a_remote_on_a_connected_azure_devops_server() {
        let server = azure(
            "tfs.fabrikam.example",
            "https://tfs.fabrikam.example/tfs/DefaultCollection",
        );
        let cloud = azure("dev.azure.com", "https://dev.azure.com/fabrikam");
        let accounts = [cloud.clone(), server.clone()];
        for url in [
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app",
            "ssh://tfs.fabrikam.example:22/tfs/DefaultCollection/Fiber/_git/app",
        ] {
            let Availability::Ready(target) =
                availability(Some(&with_remotes(&[("origin", url)])), &accounts)
            else {
                panic!("{url} is not ready");
            };
            assert_eq!(target.host, "tfs.fabrikam.example");
            assert_eq!(target.full_name, "DefaultCollection/Fiber/app");
            assert_eq!(target.connected, server);
        }
        // Another collection on the server has no account.
        let other = with_remotes(&[(
            "origin",
            "https://tfs.fabrikam.example/tfs/Other/Fiber/_git/app",
        )]);
        assert_eq!(
            availability(Some(&other), &accounts),
            Availability::NoAccount("tfs.fabrikam.example".into())
        );
        // Without the server's account, its `_git` remotes are no provider's.
        let unknown = with_remotes(&[(
            "origin",
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app",
        )]);
        assert_eq!(
            availability(Some(&unknown), std::slice::from_ref(&cloud)),
            Availability::NoAccount("tfs.fabrikam.example".into())
        );
        // Azure DevOps Services is unchanged.
        let Availability::Ready(target) = availability(
            Some(&with_remotes(&[(
                "origin",
                "https://dev.azure.com/fabrikam/Fiber/_git/app",
            )])),
            &accounts,
        ) else {
            panic!("dev.azure.com is not ready");
        };
        assert_eq!(target.connected, cloud);
        assert_eq!(target.full_name, "fabrikam/Fiber/app");
    }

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

    #[test]
    fn names_a_branch_after_an_issue() {
        assert_eq!(
            issue_branch(9, "Crash on empty repo"),
            "9-crash-on-empty-repo"
        );
        assert_eq!(
            issue_branch(42, "Can't open: \"Häagen\" folder!"),
            "42-can-t-open-h-agen-folder"
        );
        assert_eq!(
            issue_branch(7, "one two three four five six seven eight"),
            "7-one-two-three-four-five-six"
        );
        assert_eq!(issue_branch(3, "???"), "3");
    }
}
