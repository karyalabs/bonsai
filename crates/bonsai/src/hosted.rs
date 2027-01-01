//! Pull requests and issues of the repository's hosted remote
//! (CONTEXT.md: Pull request): a list beside the sidebar, filtered by state and
//! paged, and a detail pane with the description, Open in Browser and, for
//! pull requests, Check Out.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use bonsai_git::{CodeOwners, MergePreview, Snapshot};
use bonsai_keychain::{Secret, TokenStore};
use bonsai_providers::{
    HttpClient, Issue, ItemKind, ItemState, Label, LineComment, LineTarget, MergeMethod, Milestone,
    Page, Person, Provider, ProviderKind, PullRequest, Reviewer, ReviewerStatus, StateFilter,
    TimelineEvent, Verdict, hosted_repository,
};
use gpui_kit::{AppContext as _, Context, Entity, EventEmitter, SharedString, Task, px};

use crate::{
    accounts::{Accounts, Connected, account_provider},
    branch_pull::BranchPull,
    changes::ChangesView,
    pending_comments::{HeldComment, Unsent},
    repository::{RepositoryEvent, RepositoryModel},
    review_progress::ReviewProgress,
    ui::{composer::ComposerState, input::InputState, menu::MenuState, textarea::TextareaState},
};

mod actions;
mod attachments;
mod checks;
mod commits;
mod composer;
mod conversation;
mod detail;
mod display;
mod edit;
mod files;
mod fresh;
mod keys;
mod line_comments;
mod lines;
mod links;
mod list;
mod local_head;
mod menus;
mod merge;
mod merge_blockers;
mod merge_options;
mod queue;
mod review;
mod reviewers;
pub(crate) mod rows;
mod search;
mod threads;
mod unsent;
pub(crate) mod watch;

pub use actions::LeftoverBranch;
pub use checks::{CheckTarget, Checks};
pub(crate) use checks::{RERUN_AGAIN, check_color, check_icon, checks_summary};
pub use commits::Commits;
#[cfg(test)]
pub(crate) use conversation::timeline_order;
pub use conversation::{Conversation, count_reaction};
pub(crate) use conversation::{EntryAt, timeline_order_with};
pub use detail::DetailSection;
pub use display::{due_text, parse_time, pull_state_color, pull_state_icon, pull_state_label};
pub(crate) use display::{label_color, not_updated, stale_note};
pub use edit::{Editing, RepoLabels};
pub use files::{Files, FilesShort};
pub use lines::{SuggestedChange, line_numbers, line_text, range_target};
pub use links::{closing_issues, link_references, link_work_items, reference_in};
pub use list::{Involves, matches_query};
pub use local_head::{FetchPullHeads, LocalHead, PullFetchStall};
pub use menus::{Candidates, Milestones};
pub use merge::MergeKey;
pub use merge_options::{MergeMessage, MergedHere};
pub use review::ReviewBox;
pub use reviewers::ReviewerStates;
pub use search::SearchStatus;
pub use threads::ThreadSummary;

use actions::ForkState;
use composer::{SavedReplies, reply_items};
use line_comments::LineSelection;
use lines::FileFacts;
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
    /// A pull request was closed, reopened, or made a draft or ready from
    /// here: the branches' badges, which list the open ones, are out of
    /// date.
    PullsChanged,
    /// Activated, the view found the accounts or the remotes it reads
    /// changed: whether the section asks to sign in is read again, so
    /// it agrees with what the view now reads.
    AvailabilityChanged,
    ManageAccounts,
    CreatePullRequest,
    CreateIssue,
    /// Open this folder (a worktree a pull request was checked out in) in
    /// a tab.
    OpenRepository(PathBuf),
    /// Select this commit, which is in the local repository, in History:
    /// `from` is a revision History walks from too, for a commit no
    /// branch reaches (a pull request's head, kept at a hidden ref).
    ShowCommit {
        sha: String,
        from: Option<String>,
    },
    /// Show this CI run in CI Runs, with the log of the job a check
    /// names; `url` is the check's page on the host, for a run CI Runs
    /// doesn't list.
    ShowCiRun {
        run: u64,
        job: crate::runs_view::JobPick,
        url: Option<String>,
    },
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

/// The account [`read_session`] reads with and the repository it reads
/// (`host/user` and `owner/name`), without its credential.
#[must_use]
pub fn read_target(snapshot: Option<&Snapshot>, env: &HostedEnv) -> Option<(String, String)> {
    let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
    match availability(snapshot, accounts.list()) {
        Availability::Ready(target) => Some((
            crate::global_inbox::feed_key(&target.connected),
            target.full_name,
        )),
        _ => None,
    }
}

/// The first page of a repository's open pull requests or issues, as an
/// account last read it: a view opening within a minute shows it rather
/// than ask for it again.
pub struct OpenPage<T> {
    full_name: String,
    /// The account that read it, as [`read_account`] names it.
    account: String,
    read_at: Instant,
    page: Page<T>,
}

impl<T> OpenPage<T> {
    /// How long a page read for something else is shown rather than read
    /// again.
    const FRESH: Duration = Duration::from_secs(60);

    #[must_use]
    pub fn new(full_name: String, account: String, read_at: Instant, page: Page<T>) -> Self {
        Self {
            full_name,
            account,
            read_at,
            page,
        }
    }

    /// The page and when it was read, when `account` read it for
    /// `full_name` under a minute ago.
    #[must_use]
    pub fn get(&self, full_name: &str, account: &str) -> Option<(&Page<T>, Instant)> {
        self.get_at(full_name, account, Instant::now())
    }

    /// [`Self::get`], as of `now`.
    fn get_at(&self, full_name: &str, account: &str, now: Instant) -> Option<(&Page<T>, Instant)> {
        (self.full_name == full_name
            && self.account == account
            && now.saturating_duration_since(self.read_at) < Self::FRESH)
            .then_some((&self.page, self.read_at))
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

impl PullInfo {
    /// The fork its branch is in, when the host said which: not for a
    /// branch of the repository itself, nor for a fork that is gone.
    #[must_use]
    pub fn known_fork(&self) -> Option<&str> {
        self.head_fork
            .as_deref()
            .filter(|fork| *fork != bonsai_providers::UNKNOWN_FORK)
    }

    /// The head as the host writes it: `fork:branch`, or the branch alone
    /// when it is the repository's own or its fork is gone.
    #[must_use]
    pub fn head_label(&self) -> String {
        match self.known_fork() {
            Some(fork) => format!("{fork}:{}", self.head),
            None => self.head.clone(),
        }
    }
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

#[allow(clippy::struct_excessive_bools)]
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
    /// The search field is emptied as it next draws, which has the window
    /// that takes.
    search_cleared: bool,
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
    /// How many times each item's events were asked for again from here,
    /// by number: part of what they are read for, so an answer to an
    /// older ask can't replace a newer one.
    events_rereads: std::collections::HashMap<u64, u64>,
    /// The work tree's `CODEOWNERS` rules, read once for the repository
    /// when a pull request is first shown, and again on Reload.
    code_owners: Option<CodeOwners>,
    /// Counts the times `code_owners` was let go (another repository,
    /// Reload), so only the newest read lands.
    code_owners_reads: u64,
    /// The count `code_owners` was read, or is being read, for.
    code_owners_for: Option<u64>,
    /// The pull request whose reviewer menu last opened: its changed
    /// files are read for `CODEOWNERS` to say who should review.
    owners_wanted: Option<u64>,
    /// Counts clicks on a pull request's commits, so only the newest one
    /// opens, and only while its pull request's commits are still shown.
    opening_commit: u64,
    /// The pull requests' heads in the local repository, and what was
    /// made from them.
    local: local_head::LocalHeads,
    /// Each pull request's CI checks, by number, loaded with its comments.
    checks: std::collections::HashMap<u64, Checks>,
    /// Why the checks shown for a pull request couldn't be read again,
    /// by number, when they couldn't: they stay, as last read.
    checks_stale: std::collections::HashMap<u64, SharedString>,
    /// The pull requests whose line comments couldn't be read, and when
    /// each is read again: the ones shown stay, as last read.
    thread_retries: fresh::Retries,
    /// The pull requests whose line comments failed to be read with
    /// their conversation, on a host that lists both at one place:
    /// they are read again with it, not by a wait of their own.
    threads_follow: std::collections::HashSet<u64>,
    /// The thread last jumped to, with its pull request: it is marked
    /// in Files, shows even in a viewed file, and is where Previous and
    /// Next go on from.
    thread_focus: Option<(u64, String)>,
    /// The thread Files scrolls to as it next draws with it.
    thread_jump: std::cell::RefCell<Option<(u64, String)>>,
    /// The jump just made, until its thread is laid out and the pane
    /// is put right on it.
    thread_settle: std::cell::RefCell<Option<threads::Settle>>,
    /// The editor for a review's summary, over the files, the pull
    /// request it holds the summary of, and the summaries written for
    /// others meanwhile.
    review_summary: Option<Entity<TextareaState>>,
    summary_for: Option<u64>,
    summaries: std::collections::HashMap<u64, String>,
    /// Whether what the summary's box holds was written for another
    /// repository or account, and goes as the box is next filled.
    summary_dropped: bool,
    /// The held-back line comment that the next line picked takes: its
    /// pull request and its id ([`HeldComment::id`]), which stays its
    /// own as others are sent or removed around it.
    moving_draft: Option<(u64, u64)>,
    /// The conversations that couldn't be read, and when each is read
    /// again.
    conversation_retries: fresh::Retries,
    /// The pull requests whose reviews couldn't be read, and when each
    /// is read again.
    reviewer_retries: fresh::Retries,
    /// The list's error is a sign-in that expired or was revoked.
    sign_in_expired: bool,
    /// Why the rows listed couldn't be read again, when they couldn't:
    /// they stay, as last read.
    list_stale: Option<SharedString>,
    /// When the list is read again after a read that failed: later each
    /// time, and not before a host that limited requests says to.
    list_watch: watch::Watch,
    /// Reads the list once that wait is over, while it shows.
    list_retry: Option<Task<()>>,
    /// Reads the selected pull request's checks again while some run.
    checks_poll: Option<Task<()>>,
    /// The pull request whose running checks are being read again: a read
    /// or the wait for one is under way, or reading again can't help.
    checks_watched: Option<u64>,
    /// When they are read again.
    checks_watch: watch::Watch,
    /// Whether the view shows: its tab and section are the ones in front.
    shown: bool,
    /// What each open pull request's host says stands between it and its
    /// merge, by number, asked each time it is selected.
    readiness: std::collections::HashMap<u64, merge_blockers::Readiness>,
    /// The pull request whose merge the host was last asked about, and
    /// when: with its checks, only once that's a while ago.
    readiness_asked: Option<(u64, Instant)>,
    /// Asks again about the selected pull request's merge after something
    /// here may have changed it; replaced, so a burst asks once.
    readiness_refresh: Option<Task<()>>,
    /// The pull request whose failed ask about its merge was asked again
    /// once by itself, as no read of its checks would: until an ask works.
    readiness_retried: Option<u64>,
    /// Asks again about the selected pull request's merge while it is in
    /// a merge queue.
    queue_poll: Option<Task<()>>,
    /// The queued pull request being asked about again: an ask or the
    /// wait for one is under way, or asking again can't help.
    queue_watched: Option<u64>,
    /// When it is asked about again.
    queue_watch: watch::Watch,
    /// How reads of a pull request that the host said has merged or
    /// closed, as a queue leaves it, have gone: later after each that
    /// fails.
    settled_watch: watch::Watch,
    /// Whether each base branch the host has answered about has a merge
    /// queue.
    queue_bases: std::collections::HashMap<String, bool>,
    /// A fork's pull request whose Check Out (or, when set, Check Out in
    /// Worktree) waits on the host saying where the fork is.
    check_out_waiting: Option<(u64, bool)>,
    /// The pull request whose failed checks are being started again.
    rerunning: Option<u64>,
    /// The pull request whose failed checks were started again and
    /// aren't listed as running yet, the head commit they're of, and how
    /// many reads since have found them so: they are read a few more
    /// times.
    checks_restarted: Option<(u64, String, usize)>,
    /// Each pull request's changed files, loaded when Files is first shown.
    files: std::collections::HashMap<u64, Files>,
    /// What the Files tab shows of each loaded file, by pull request, in
    /// the order of `files`.
    file_facts: std::collections::HashMap<u64, Vec<FileFacts>>,
    /// Each pull request's line comments, loaded with its files.
    line_comments: std::collections::HashMap<u64, Vec<LineComment>>,
    /// What each pull request's line comments and files come to, kept
    /// from one frame to the next until either changes (see
    /// [`Self::thread_index`]).
    thread_index:
        std::cell::RefCell<std::collections::HashMap<u64, std::rc::Rc<threads::ThreadIndex>>>,
    /// How many times that was worked out.
    #[cfg(test)]
    thread_index_builds: std::cell::Cell<usize>,
    /// The editor for a new line comment, and the line it is for.
    line_composer: Option<Entity<TextareaState>>,
    line_target: Option<(u64, LineTarget)>,
    /// The lines of a diff picked with the pointer, which the line
    /// composer's target covers.
    line_selection: Option<LineSelection>,
    /// Whether the pointer is down on a diff, picking lines as it moves.
    picking_lines: bool,
    /// The rows of the list of items, of which only those on screen are
    /// drawn.
    item_rows: rows::Rows<()>,
    /// The selected item whose row the list last scrolled into view.
    revealed: std::cell::Cell<Option<u64>>,
    /// The keyboard in the list: see [`crate::list_keys`].
    list_keys: crate::list_keys::ListKeys,
    /// The rows of the detail pane, for the item and section it shows.
    detail_list: rows::Rows<(u64, DetailSection)>,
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
    /// The pull request whose merge was asked for before the host had
    /// said how its base branch takes merges: it goes once it has.
    merge_when_ready: Option<u64>,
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
    /// Sends what is being written on ⌘Enter: see [`keys`]. Set on
    /// first render, which has the window.
    keys: Option<gpui_kit::Subscription>,
    /// Why the last merge, comment or close failed, by item.
    action_error: Option<(u64, SharedString)>,
    /// The new comment, created on first render.
    composer: Option<Entity<TextareaState>>,
    /// The box around it that offers people for `@` and items for `#`.
    comment_box: Option<Entity<ComposerState>>,
    /// What follows the `@` the comment's caret is in, while it is.
    mention_query: Option<SharedString>,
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
    /// The pull requests whose files shown aren't all it changes, or
    /// haven't all their lines, and why: see [`files::FilesShort`].
    files_short: std::collections::HashMap<u64, files::FilesShort>,
    /// The pull requests with more commits than the ones shown, which
    /// are as many as are read.
    commits_more: std::collections::HashSet<u64>,
    /// The pull requests whose files couldn't be read at the last try:
    /// read again as they next show after the list is.
    files_failed: std::collections::HashSet<u64>,
    /// Counts Reload, which reads a pull request's files again whatever
    /// its head commit: see [`fresh::Stamp`].
    reloads: u64,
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
    /// How many times each pull request's reviews were asked for, by
    /// number: only the latest ask's answer is taken.
    reviewer_reads: std::collections::HashMap<u64, u64>,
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
    /// The repository's branch badges, which read the open pull requests
    /// too: the list first opens on a page they read under a minute ago.
    branch_pull: Option<Entity<BranchPull>>,
    /// The repository's Changes, whose commit composer reads the open
    /// issues for Close an Issue: the list first opens on that page too.
    changes: Option<Entity<ChangesView>>,
}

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
        // What a menu offers is read when it first opens, and kept. Only
        // as it opens: a read that failed isn't tried again while it shows.
        cx.observe(&reviewers_menu, {
            let mut was_open = false;
            move |this: &mut Self, menu, cx| {
                let open = menu.read(cx).is_open();
                if open && !was_open {
                    this.load_reviewer_choices(cx);
                }
                was_open = open;
            }
        })
        .detach();
        cx.observe(&assignees_menu, {
            let mut was_open = false;
            move |this: &mut Self, menu, cx| {
                let open = menu.read(cx).is_open();
                if open && !was_open {
                    this.load_assignee_choices(cx);
                }
                was_open = open;
            }
        })
        .detach();
        cx.observe(&milestone_menu, {
            let mut was_open = false;
            move |this: &mut Self, menu, cx| {
                let open = menu.read(cx).is_open();
                if open && !was_open {
                    this.load_milestone_choices(cx);
                }
                was_open = open;
            }
        })
        .detach();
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
            keys: None,
            kind,
            env,
            model,
            availability: Availability::NoRemote,
            filter: StateFilter::Open,
            involves: Involves::Everyone,
            query: String::new(),
            search: None,
            search_hint: "",
            search_cleared: false,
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
            events_rereads: std::collections::HashMap::new(),
            code_owners: None,
            code_owners_reads: 0,
            code_owners_for: None,
            owners_wanted: None,
            opening_commit: 0,
            local: local_head::LocalHeads::default(),
            checks: std::collections::HashMap::new(),
            checks_stale: std::collections::HashMap::new(),
            thread_retries: fresh::Retries::default(),
            threads_follow: std::collections::HashSet::new(),
            thread_focus: None,
            thread_jump: std::cell::RefCell::new(None),
            thread_settle: std::cell::RefCell::new(None),
            review_summary: None,
            summary_for: None,
            summaries: std::collections::HashMap::new(),
            summary_dropped: false,
            moving_draft: None,
            conversation_retries: fresh::Retries::default(),
            reviewer_retries: fresh::Retries::default(),
            readiness: std::collections::HashMap::new(),
            readiness_refresh: None,
            readiness_retried: None,
            queue_poll: None,
            queue_watched: None,
            queue_watch: watch::Watch::default(),
            settled_watch: watch::Watch::default(),
            queue_bases: std::collections::HashMap::new(),
            check_out_waiting: None,
            sign_in_expired: false,
            list_stale: None,
            list_watch: watch::Watch::default(),
            list_retry: None,
            checks_poll: None,
            checks_watched: None,
            checks_watch: watch::Watch::default(),
            readiness_asked: None,
            shown: true,
            rerunning: None,
            checks_restarted: None,
            files: std::collections::HashMap::new(),
            file_facts: std::collections::HashMap::new(),
            line_comments: std::collections::HashMap::new(),
            thread_index: std::cell::RefCell::default(),
            #[cfg(test)]
            thread_index_builds: std::cell::Cell::new(0),
            line_composer: None,
            line_target: None,
            line_selection: None,
            picking_lines: false,
            item_rows: rows::Rows::new(),
            revealed: std::cell::Cell::new(None),
            list_keys: crate::list_keys::ListKeys::default(),
            detail_list: rows::Rows::new(),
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
            merge_when_ready: None,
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
            mention_query: None,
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
            files_short: std::collections::HashMap::new(),
            files_failed: std::collections::HashSet::new(),
            commits_more: std::collections::HashSet::new(),
            reloads: 0,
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
            reviewer_reads: std::collections::HashMap::new(),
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
            branch_pull: None,
            changes: None,
        }
    }

    /// Has the list of pull requests first open on the page the branch
    /// badges read, when that was under a minute ago.
    pub fn set_branch_pull(&mut self, branch_pull: Entity<BranchPull>) {
        self.branch_pull = Some(branch_pull);
    }

    /// Has the list of issues first open on the page the commit composer
    /// read for Close an Issue, when that was under a minute ago.
    pub fn set_changes(&mut self, changes: Entity<ChangesView>) {
        self.changes = Some(changes);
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
        // Checks that couldn't be read, as when the sign-in expired, are
        // read again as they next show: it may have been mended.
        self.checks_watched = None;
        let accounts = self.accounts();
        let next = availability(self.model.read(cx).snapshot(), accounts.list());
        if next != self.availability || !self.started {
            self.availability = next;
            cx.emit(HostedEvent::AvailabilityChanged);
            self.relist();
            self.started = true;
            self.selected = None;
            // These go by number, which another repository's pull
            // requests share.
            self.merge_message = None;
            self.merged_here = None;
            self.merge_when_ready = None;
            self.base_menu_for = None;
            self.delete_choice = None;
            self.branch_settings.clear();
            self.repository_setting = None;
            self.read_for.clear();
            self.conversations.clear();
            self.conversation_retries.clear();
            self.reviewer_retries.clear();
            self.thread_retries.clear();
            self.threads_follow.clear();
            self.thread_focus = None;
            self.drop_thread_jump();
            self.summaries.clear();
            // The summary in the box was written for the old
            // repository's pull request: with no pull request to be
            // for, it is dropped as the box is next filled (see
            // `swap_summary`), and the box doesn't show until then.
            // Before, it stayed for the same number here.
            self.summary_for = None;
            self.summary_dropped = true;
            self.moving_draft = None;
            self.events.clear();
            self.files.clear();
            self.files_head.clear();
            self.files_short.clear();
            self.files_failed.clear();
            self.commits_more.clear();
            self.line_comments.clear();
            self.thread_index.get_mut().clear();
            self.file_facts.clear();
            // The heads fetched, and the diffs made from them, are the
            // old repository's pull requests'.
            self.forget_local_heads();
            // Another repository has its own, and another account may
            // see others; a read still out for the old one is dropped.
            self.forget_code_owners();
            self.candidates = None;
            self.teams = None;
            self.milestones = None;
            self.owners_wanted = None;
            self.reviewers_menu_for = None;
            self.assignees_menu_for = None;
            self.milestone_menu_for = None;
            self.commits.clear();
            self.checks.clear();
            self.checks_stale.clear();
            // Whether a branch has a merge queue is the old repository's
            // (or what the old account could see), and so is the pull
            // request its reads followed.
            self.queue_bases.clear();
            self.unfollow_queue();
            self.queue_watch.succeeded();
            self.settled_watch.succeeded();
            self.load_unsent(cx);
            self.restart_list(cx);
        } else if (self.error.is_some() || self.list_stale.is_some()) && !self.loading {
            // Shown again, or the accounts were looked at: a list that
            // couldn't be read is read again, as after signing in again;
            // once the wait after the read that failed is over, where
            // reading again later can help.
            match self.list_watch.held(cx.background_executor().now()) {
                Some(left) => self.retry_list(left, cx),
                None => self.read_unread_list(cx),
            }
        } else if let Some(number) = self.selected {
            // Shown again: its merge may have moved on meanwhile.
            self.refresh_readiness(number, cx);
        }
    }

    /// Whether the list couldn't be read because the sign-in expired or
    /// was revoked: the page offers to sign in again.
    #[must_use]
    pub fn sign_in_expired(&self) -> bool {
        self.sign_in_expired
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

    fn item_kind(&self) -> ItemKind {
        match self.kind {
            HostedKind::PullRequests => ItemKind::PullRequest,
            HostedKind::Issues => ItemKind::Issue,
        }
    }

    /// Whether the view has nothing to list until an account is added, so
    /// it can take the whole window for that.
    #[must_use]
    pub fn needs_account(&self) -> bool {
        matches!(self.availability, Availability::NoAccount(_))
    }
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
                    more_push_urls: 0,
                    renamed_default_from: None,
                })
                .collect(),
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
    fn a_push_url_to_a_fork_makes_pull_requests_come_from_the_fork() {
        let connected = Connected {
            account: bonsai_providers::Account {
                kind: ProviderKind::GitHub,
                host: "github.com".into(),
                api_url: "https://api.github.com".into(),
                username: "ada".into(),
                display_name: None,
                avatar_url: None,
            },
            method: crate::accounts::SignInMethod::Token,
        };
        let target = Target {
            remote: "origin".into(),
            host: "github.com".into(),
            full_name: "karya/engine".into(),
            connected,
        };
        let mut snapshot = with_remotes(&[("origin", "https://github.com/karya/engine.git")]);
        assert_eq!(
            crate::create_pull_sheet::head_remote(&snapshot, &target, "fix"),
            ("origin".into(), None)
        );
        // Fetched from the repository, pushed to Ada's fork.
        snapshot.remotes[0].push_url = Some("git@github.com:ada/engine.git".into());
        assert_eq!(
            crate::create_pull_sheet::head_remote(&snapshot, &target, "fix"),
            ("origin".into(), Some("ada/engine".into()))
        );

        // A branch pulling from origin and pushing to a fork remote with
        // another name goes to that fork, pushed or not.
        let mut snapshot = with_remotes(&[
            ("origin", "https://github.com/karya/engine.git"),
            ("old", "https://github.com/ada/engine-old.git"),
            ("mine", "https://github.com/ada/engine-renamed.git"),
        ]);
        snapshot.branches.push(bonsai_git::Branch {
            name: "fix".into(),
            oid: bonsai_git::Oid::new("a".repeat(40)),
            is_head: true,
            upstream: Some(bonsai_git::Tracking {
                name: "origin/main".into(),
                gone: false,
                ahead: 2,
                behind: 0,
            }),
            push: Some(bonsai_git::PushTarget {
                remote: "mine".into(),
                branch: "fix".into(),
                tracking: None,
            }),
        });
        assert_eq!(
            crate::create_pull_sheet::head_remote(&snapshot, &target, "fix"),
            ("mine".into(), Some("ada/engine-renamed".into()))
        );
        assert!(crate::create_pull_sheet::needs_push(
            &snapshot, "mine", "fix"
        ));
        snapshot.branches[0].push.as_mut().unwrap().tracking = Some(bonsai_git::Tracking {
            name: "mine/fix".into(),
            gone: false,
            ahead: 0,
            behind: 0,
        });
        assert!(!crate::create_pull_sheet::needs_push(
            &snapshot, "mine", "fix"
        ));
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
    fn a_kept_open_page_is_for_its_repository_and_account_for_a_minute() {
        let read_at = Instant::now();
        let kept = OpenPage::new(
            "ada/engine".into(),
            "github.com/ada".into(),
            read_at,
            Page {
                items: vec![1_u64, 2],
                next: None,
            },
        );
        let (page, at) = kept
            .get_at("ada/engine", "github.com/ada", read_at)
            .expect("just read");
        assert_eq!(page.items, [1, 2]);
        assert_eq!(at, read_at);
        let later = read_at + Duration::from_secs(59);
        assert!(kept.get_at("ada/engine", "github.com/ada", later).is_some());
        // Another repository, or another account.
        assert!(
            kept.get_at("ada/other", "github.com/ada", read_at)
                .is_none()
        );
        assert!(
            kept.get_at("ada/engine", "github.com/grace", read_at)
                .is_none()
        );
        // Over a minute old.
        let old = read_at + Duration::from_secs(61);
        assert!(kept.get_at("ada/engine", "github.com/ada", old).is_none());
    }
}
