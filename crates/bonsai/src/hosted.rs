//! Pull requests and issues of the repository's hosted remote
//! (CONTEXT.md: Pull request): a list beside the sidebar, filtered by state and
//! paged, and a detail pane with the description, Open in Browser and, for
//! pull requests, Check Out.

use std::{
    fmt::Write as _,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use bonsai_git::{CodeOwners, MergePreview, NewWorktree, Snapshot};
use bonsai_keychain::{Secret, TokenStore};
use bonsai_providers::{
    AttachTo, ChangedFile, Check, CheckState, Comment, DraftComment, EventKind, FileChange,
    HttpClient, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, Label, LineComment, LineTarget,
    MergeMethod, Milestone, Person, Provider, ProviderKind, PullCommit, PullRequest, REACTIONS,
    Reaction, Reviewer, ReviewerStatus, StateFilter, TimelineEvent, Verdict, hosted_repository,
    reaction_emoji,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, ExternalPaths,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Task, Window, div, prelude::FluentBuilder as _, px,
    rgb,
};

use crate::{
    accounts::{Accounts, Connected, account_provider},
    activity_panel::ago,
    pending_comments::{HeldComment, Unsent},
    repository::{RepositoryEvent, RepositoryModel},
    review_progress::{HostMark, ReviewProgress},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        checkbox::Checkbox,
        composer::{Composer, ComposerEvent, ComposerState, ComposerSuggestion},
        empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
        input::{Input, InputEvent, InputState},
        markdown::markdown,
        menu::{Menu, MenuItem, MenuState},
        spinner::Spinner,
        tag::Tag,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

mod fresh;
mod merge_blockers;
mod merge_options;
mod reviewers;
mod search;
mod unsent;

pub use merge_options::{MergeMessage, MergedHere};
pub use search::SearchStatus;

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

/// The pull request or issue a link to `home`'s pages names: its number,
/// and whether the link says it is a pull request.
#[must_use]
pub fn reference_in(url: &str, home: &str) -> Option<(u64, bool)> {
    let rest = url.strip_prefix(home)?.strip_prefix('/')?;
    // An Azure Boards work item, under the project's page.
    if let Some(number) = rest.strip_prefix(WORK_ITEMS) {
        let number = number.split(['#', '?', '/']).next()?.parse::<u64>().ok()?;
        return Some((number, false));
    }
    let rest = rest.strip_prefix("-/").unwrap_or(rest);
    let (page, number) = rest.split_once('/')?;
    let number = number.split(['#', '?', '/']).next()?.parse::<u64>().ok()?;
    match page {
        "issues" => Some((number, false)),
        "pull" | "pulls" | "merge_requests" | "pull-requests" => Some((number, true)),
        _ => None,
    }
}

/// `body` with its `#12` references (and GitLab's `!12`) made into links
/// to their pages under `home`, the repository's page, outside code.
#[must_use]
pub fn link_references(body: &str, home: &str, gitlab: bool) -> String {
    let issues = if gitlab { "-/issues" } else { "issues" };
    link_with(body, home, issues, gitlab)
}

/// Where Azure DevOps keeps a work item, after the project's page.
const WORK_ITEMS: &str = "_workitems/edit/";

/// `body` with its `#12` references made into links to Azure Boards work
/// items under `project`, the project's page, outside code.
#[must_use]
pub fn link_work_items(body: &str, project: &str) -> String {
    link_with(body, project, WORK_ITEMS.trim_end_matches('/'), false)
}

/// Links `#12` to `{home}/{issues}/12`, and GitLab's `!12` to its merge
/// request.
fn link_with(body: &str, home: &str, issues: &str, gitlab: bool) -> String {
    let mut out = String::with_capacity(body.len());
    let mut fenced = false;
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            out.push_str(line);
            continue;
        }
        if fenced || line.starts_with("    ") || line.starts_with('\t') {
            out.push_str(line);
            continue;
        }
        // Odd pieces between backticks are inline code.
        for (k, piece) in line.split('`').enumerate() {
            if k > 0 {
                out.push('`');
            }
            if k % 2 == 1 {
                out.push_str(piece);
            } else {
                link_piece(piece, home, issues, gitlab, &mut out);
            }
        }
    }
    out
}

fn link_piece(text: &str, home: &str, issues: &str, gitlab: bool, out: &mut String) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let sign = chars[i];
        let starts = sign == '#' || (gitlab && sign == '!');
        let before_ok = i == 0 || chars[i - 1].is_whitespace() || "([,;:".contains(chars[i - 1]);
        if starts && before_ok {
            let mut end = i + 1;
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            let after_ok =
                end == chars.len() || !(chars[end].is_alphanumeric() || chars[end] == '_');
            // `[#12](…)` is already a link.
            let in_link = i > 0 && chars[i - 1] == '[';
            if end > i + 1 && after_ok && !in_link {
                let digits: String = chars[i + 1..end].iter().collect();
                let page = if sign == '!' {
                    "-/merge_requests"
                } else {
                    issues
                };
                let _ = write!(out, "[{sign}{digits}]({home}/{page}/{digits})");
                i = end;
                continue;
            }
        }
        out.push(sign);
        i += 1;
    }
}

/// The issues of `full_name` that a pull request's description says it
/// closes, in the order it names them: `Closes #12`, `fixes owner/repo#3`,
/// or `Resolves https://host/owner/repo/issues/4`, as GitHub, GitLab and
/// Gitea read them.
#[must_use]
pub fn closing_issues(body: &str, full_name: &str) -> Vec<u64> {
    const KEYWORDS: [&str; 9] = [
        "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
    ];
    let words: Vec<&str> = body
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|w| !w.is_empty())
        .collect();
    let mut found = Vec::new();
    for pair in words.windows(2) {
        let keyword = pair[0]
            .trim_end_matches(':')
            .trim_start_matches(['(', '[', '*', '_'])
            .to_ascii_lowercase();
        if !KEYWORDS.contains(&keyword.as_str()) {
            continue;
        }
        let reference = pair[1].trim_end_matches(['.', ')', ']', ';', '!', '*', '_']);
        let number = if let Some(n) = reference.strip_prefix('#') {
            n.parse::<u64>().ok()
        } else if let Some((repo, n)) = reference.split_once('#') {
            repo.eq_ignore_ascii_case(full_name)
                .then(|| n.parse::<u64>().ok())
                .flatten()
        } else if let Some((before, n)) = reference
            .split_once("/-/issues/")
            .or_else(|| reference.split_once("/issues/"))
        {
            before
                .to_ascii_lowercase()
                .ends_with(&format!("/{}", full_name.to_ascii_lowercase()))
                .then(|| n.trim_end_matches('/').parse::<u64>().ok())
                .flatten()
        } else {
            None
        };
        if let Some(number) = number
            && !found.contains(&number)
        {
            found.push(number);
        }
    }
    found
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

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Reads an RFC 3339 time such as `2026-11-12T09:00:00Z` or
/// `2026-11-02T09:00:00.000000+00:00`.
#[must_use]
pub fn parse_time(text: &str) -> Option<SystemTime> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
    let mut seconds = days * 86_400 + number(11..13)? * 3_600 + number(14..16)? * 60;
    seconds += number(17..19)?;
    // The offset follows the seconds and any fraction.
    let rest = text
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign @ ('+' | '-')) = rest.chars().next() {
        let hours: i64 = rest.get(1..3)?.parse().ok()?;
        let minutes: i64 = rest.get(4..6)?.parse().ok()?;
        let offset = hours * 3_600 + minutes * 60;
        seconds -= if sign == '+' { offset } else { -offset };
    }
    let seconds = u64::try_from(seconds).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

fn when(text: &str) -> String {
    parse_time(text).map_or_else(|| text.get(..10).unwrap_or(text).to_owned(), ago)
}

fn comment_count(n: u32) -> String {
    if n == 1 {
        "1 comment".to_owned()
    } else {
        format!("{n} comments")
    }
}

/// An item's state in words: "Not Planned" for an issue closed that way.
fn item_state_label(item: &Item) -> &'static str {
    if item.not_planned && item.state == ItemState::Closed {
        "Not Planned"
    } else {
        state_label(item.state)
    }
}

fn item_icon(kind: HostedKind, item: &Item) -> LucideIcon {
    if item.not_planned && item.state == ItemState::Closed {
        LucideIcon::CircleSlash
    } else {
        state_icon(kind, item.state)
    }
}

fn item_color(item: &Item, cx: &App) -> gpui_kit::Hsla {
    if item.not_planned && item.state == ItemState::Closed {
        UiTheme::read(cx).colors.muted_foreground.into()
    } else {
        state_color(item.state, cx)
    }
}

fn state_label(state: ItemState) -> &'static str {
    match state {
        ItemState::Open => "Open",
        ItemState::Draft => "Draft",
        ItemState::Merged => "Merged",
        ItemState::Closed => "Closed",
    }
}

/// How a pull request's state reads, such as "Merged".
#[must_use]
pub fn pull_state_label(state: ItemState) -> &'static str {
    state_label(state)
}

/// The icon Pull Requests marks a pull request in `state` with.
#[must_use]
pub fn pull_state_icon(state: ItemState) -> LucideIcon {
    state_icon(HostedKind::PullRequests, state)
}

/// The color Pull Requests marks a pull request in `state` with.
#[must_use]
pub fn pull_state_color(state: ItemState, cx: &App) -> gpui_kit::Hsla {
    state_color(state, cx)
}

fn state_icon(kind: HostedKind, state: ItemState) -> LucideIcon {
    match (kind, state) {
        (HostedKind::Issues, ItemState::Closed) => LucideIcon::CircleCheck,
        (HostedKind::Issues, _) => LucideIcon::CircleDot,
        (_, ItemState::Open) => LucideIcon::GitPullRequest,
        (_, ItemState::Draft) => LucideIcon::GitPullRequestDraft,
        (_, ItemState::Merged) => LucideIcon::GitMerge,
        (_, ItemState::Closed) => LucideIcon::GitPullRequestClosed,
    }
}

/// A color for a new label, picked from its name so the same name always
/// gets the same one.
fn label_color_for(name: &str) -> &'static str {
    const COLORS: [&str; 10] = [
        "d73a4a", "e99695", "f9d0c4", "fbca04", "0e8a16", "c2e0c6", "1d76db", "bfdadc", "5319e7",
        "d4c5f9",
    ];
    let sum = name.bytes().fold(0usize, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    COLORS[sum % COLORS.len()]
}

pub(crate) fn label_color(label: &Label) -> Option<gpui_kit::Rgba> {
    let hex = label.color.as_deref()?.trim_start_matches('#');
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
        .map(rgb)
}

/// Whose pull requests or issues the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Involves {
    #[default]
    Everyone,
    /// Opened by the signed-in account.
    Mine,
    /// Pull requests the signed-in account is asked to review.
    ReviewRequested,
    /// Issues assigned to the signed-in account.
    Assigned,
}

/// Whether `item` belongs in the list under `involves`, for the account
/// `me`.
fn involves_me(item: &Item, me: Option<&str>, involves: Involves) -> bool {
    let Some(me) = me else {
        return involves == Involves::Everyone;
    };
    match involves {
        Involves::Everyone => true,
        Involves::Mine => item.author.username.eq_ignore_ascii_case(me),
        Involves::ReviewRequested => item
            .pull
            .as_ref()
            .is_some_and(|pull| pull.reviewers.iter().any(|r| r.is_person(me))),
        Involves::Assigned => item.assignees.iter().any(|a| a.eq_ignore_ascii_case(me)),
    }
}

/// What the list shows of the loaded items, and the counts its header
/// shows, worked out when the items, whose they are or the query change
/// rather than on every frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ListCache {
    /// The positions in the items of those shown, in order.
    shown: Vec<usize>,
    /// Each item's position in the items, by number: the first, should a
    /// page repeat one.
    positions: std::collections::HashMap<u64, usize>,
    /// Pull requests waiting on the account's review.
    to_review: usize,
    /// Issues assigned to the account.
    assigned: usize,
    /// Open items, drafts included.
    open: usize,
    /// Whether an item has changed since, so the list and counts may be
    /// out of date. Positions stay right: items keep their numbers.
    stale: bool,
}

impl ListCache {
    fn new(
        items: &[Item],
        me: Option<&str>,
        involves: Involves,
        matches: impl Fn(&Item) -> bool,
    ) -> Self {
        let mut cache = Self::default();
        for (i, item) in items.iter().enumerate() {
            cache.positions.entry(item.number).or_insert(i);
            if involves_me(item, me, involves) && matches(item) {
                cache.shown.push(i);
            }
            cache.to_review += usize::from(involves_me(item, me, Involves::ReviewRequested));
            cache.assigned += usize::from(involves_me(item, me, Involves::Assigned));
            cache.open += usize::from(matches!(item.state, ItemState::Open | ItemState::Draft));
        }
        cache
    }
}

const FILTERS: [(StateFilter, &str); 3] = [
    (StateFilter::Open, "Open"),
    (StateFilter::Closed, "Closed"),
    (StateFilter::All, "All"),
];

/// Replies kept for reuse in comments, on this Mac, beside the accounts
/// file, newest last.
#[derive(Debug, Default)]
struct SavedReplies {
    path: PathBuf,
    replies: Vec<String>,
}

impl SavedReplies {
    fn load(path: PathBuf) -> Self {
        let replies = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, replies }
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.replies) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}

/// A saved reply's first line, shortened, for its menu entry.
fn reply_title(reply: &str) -> String {
    let first = reply
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if first.chars().count() > 48 {
        format!("{}…", first.chars().take(47).collect::<String>())
    } else {
        first.to_owned()
    }
}

fn reply_items(replies: &[String], this: &gpui_kit::WeakEntity<HostedView>) -> Vec<MenuItem> {
    let mut items = vec![MenuItem::label("hosted.replies.heading", "Saved Replies")];
    if replies.is_empty() {
        items.push(MenuItem::label(
            "hosted.replies.none",
            "Write a reply, then save it here to use it again.",
        ));
    }
    for (index, reply) in replies.iter().enumerate() {
        let this = this.clone();
        let text = reply.clone();
        let mut item = MenuItem::new(("hosted.replies.use", index), reply_title(reply));
        if reply.lines().count() > 1 {
            item = item.description(format!("{} lines", reply.lines().count()));
        }
        items.push(item.on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.insert_saved_reply(&text, window, cx));
        }));
    }
    items.push(MenuItem::separator());
    let save = this.clone();
    items.push(
        MenuItem::new("hosted.replies.save", "Save This Reply")
            .icon(LucideIcon::BookmarkPlus)
            .on_click(move |_, _, cx| {
                let _ = save.update(cx, HostedView::save_reply);
            }),
    );
    if !replies.is_empty() {
        let remove: Vec<MenuItem> = replies
            .iter()
            .enumerate()
            .map(|(index, reply)| {
                let this = this.clone();
                MenuItem::new(("hosted.replies.remove", index), reply_title(reply)).on_click(
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.remove_saved_reply(index, cx));
                    },
                )
            })
            .collect();
        items.push(MenuItem::submenu("hosted.replies.remove", "Remove", remove));
    }
    items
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

/// Where one comment is in being edited or deleted.
struct CommentState {
    editing: Option<Entity<TextareaState>>,
    confirming: bool,
    saving: bool,
}

impl CommentState {
    fn of(view: &HostedView, number: u64, id: &str) -> Self {
        Self {
            editing: view
                .comment_edit
                .as_ref()
                .filter(|(n, edited, _)| *n == number && edited == id)
                .map(|(_, _, editor)| editor.clone()),
            confirming: view.confirming_delete_comment() == Some(id),
            saving: view.saving_comment.as_deref() == Some(id),
        }
    }

    /// Neither being edited nor waiting for its deletion to be confirmed.
    fn idle(&self) -> bool {
        self.editing.is_none() && !self.confirming
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Milestones {
    Loading,
    Loaded(Vec<Milestone>),
    Failed(SharedString),
}

/// Counts one more (or one fewer) `content` reaction, keeping them in
/// [`REACTIONS`] order and dropping one nobody has left.
pub fn count_reaction(reactions: &mut Vec<Reaction>, content: &str, added: bool) {
    if let Some(i) = reactions.iter().position(|r| r.content == content) {
        if added {
            reactions[i].count += 1;
        } else if reactions[i].count <= 1 {
            reactions.remove(i);
        } else {
            reactions[i].count -= 1;
        }
    } else if added {
        let rank = |c: &str| {
            REACTIONS
                .iter()
                .position(|r| *r == c)
                .unwrap_or(REACTIONS.len())
        };
        let at = reactions
            .iter()
            .position(|r| rank(&r.content) > rank(content))
            .unwrap_or(reactions.len());
        reactions.insert(
            at,
            Reaction {
                content: content.to_owned(),
                count: 1,
            },
        );
    }
}

/// How a milestone's due date reads: "Due Dec 10, 2026".
#[must_use]
pub fn due_text(due_on: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = due_on.splitn(3, '-').map(str::parse::<usize>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(year)), Some(Ok(month @ 1..=12)), Some(Ok(day))) => {
            format!("Due {} {day}, {year}", MONTHS[month - 1])
        }
        _ => format!("Due {due_on}"),
    }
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
pub enum Conversation {
    Loading,
    Loaded(Vec<Comment>),
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commits {
    Loading,
    Loaded(Vec<PullCommit>),
    Failed(SharedString),
}

/// What a pull request's detail shows below its description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailSection {
    Conversation,
    Commits,
    Files,
}

impl DetailSection {
    fn key(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Commits => "commits",
            Self::Files => "files",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "commits" => Self::Commits,
            "files" => Self::Files,
            _ => Self::Conversation,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Files {
    Loading,
    Loaded(Vec<ChangedFile>),
    Failed(SharedString),
}

/// A diff line's text without its leading `+`, `-` or space, which the
/// row's bar shows instead. A `\ No newline at end of file` note has no
/// such mark, so it stays whole.
#[must_use]
pub fn line_text(line: &str) -> &str {
    if line.starts_with('\\') {
        return line;
    }
    line.get(1..).unwrap_or_default()
}

/// Each line of a unified diff's hunks with its old and new line number:
/// `None` on the side a line isn't on, and for `@@` headers.
#[must_use]
pub fn line_numbers(patch: &str) -> Vec<(Option<u32>, Option<u32>)> {
    line_numbers_iter(patch).collect()
}

/// [`line_numbers`] a line at a time, so a caller can stop early.
fn line_numbers_iter(patch: &str) -> impl Iterator<Item = (Option<u32>, Option<u32>)> + '_ {
    let (mut old, mut new) = (0u32, 0u32);
    patch.lines().map(move |line| {
        if let Some(header) = line.strip_prefix("@@ ") {
            // @@ -12,3 +14,5 @@
            let mut parts = header.split_whitespace();
            let start = |part: Option<&str>, sign: char| {
                part.and_then(|p| p.strip_prefix(sign))
                    .and_then(|p| p.split(',').next())
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(1)
            };
            old = start(parts.next(), '-');
            new = start(parts.next(), '+');
            (None, None)
        } else if line.starts_with('+') {
            new += 1;
            (None, Some(new - 1))
        } else if line.starts_with('-') {
            old += 1;
            (Some(old - 1), None)
        } else if line.starts_with('\\') {
            // "\ No newline at end of file"
            (None, None)
        } else {
            old += 1;
            new += 1;
            (Some(old - 1), Some(new - 1))
        }
    })
}

/// Lines of one file's diff shown before pointing to the browser.
const PATCH_LINES: usize = 400;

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

/// The comment target for rows `anchor` to `head` of a file's diff, in
/// either order, and the first and last rows it covers. The rows stay in
/// the anchor's hunk, and lines that aren't in the file (`@@` headers)
/// are left off the ends. `None` when no row there is a line.
#[must_use]
pub fn range_target(
    file: &ChangedFile,
    anchor: usize,
    head: usize,
) -> Option<((usize, usize), LineTarget)> {
    let patch = file.patch.as_deref()?;
    let lines: Vec<&str> = patch.lines().take(PATCH_LINES).collect();
    let numbers: Vec<_> = line_numbers_iter(patch).take(lines.len()).collect();
    let positions = diff_positions(patch);
    let hunk = |row: usize| lines[..=row].iter().filter(|l| l.starts_with("@@")).count();
    let anchor = anchor.min(lines.len().checked_sub(1)?);
    let head = head.min(lines.len() - 1);
    // Up to the edge of the anchor's hunk.
    let head = if head >= anchor {
        (anchor..=head)
            .take_while(|r| *r == anchor || hunk(*r) == hunk(anchor))
            .last()?
    } else {
        (head..=anchor)
            .rev()
            .take_while(|r| *r == anchor || hunk(*r) == hunk(anchor))
            .last()?
    };
    let (low, high) = (anchor.min(head), anchor.max(head));
    let is_line = |r: &usize| numbers[*r] != (None, None);
    let first = (low..=high).find(is_line)?;
    let last = (low..=high).rev().find(is_line)?;
    let (old_line, new_line) = numbers[last];
    let start = (first != last).then(|| {
        let (old, new) = numbers[first];
        bonsai_providers::RangeStart {
            old_line: old,
            new_line: new,
            start_position: positions[first],
            end_position: positions[last],
        }
    });
    Some((
        (first, last),
        LineTarget {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            old_line,
            new_line,
            start,
        },
    ))
}

/// Where each row of a diff sits on both sides, as `(old, new)`: an added
/// line counts as the old line after it, and a removed line as the new
/// line after it (`RangeStart::start_position`).
fn diff_positions(patch: &str) -> Vec<(u32, u32)> {
    let (mut old, mut new) = (0u32, 0u32);
    patch
        .lines()
        .take(PATCH_LINES)
        .map(|line| {
            let at = (old, new);
            if let Some(header) = line.strip_prefix("@@ ") {
                let mut parts = header.split_whitespace();
                let start = |part: Option<&str>, sign: char| {
                    part.and_then(|p| p.strip_prefix(sign))
                        .and_then(|p| p.split(',').next())
                        .and_then(|n| n.parse::<u32>().ok())
                        .unwrap_or(1)
                };
                old = start(parts.next(), '-');
                new = start(parts.next(), '+');
                return (0, 0);
            }
            if line.starts_with('+') {
                new += 1;
            } else if line.starts_with('-') {
                old += 1;
            } else if !line.starts_with('\\') {
                old += 1;
                new += 1;
            }
            at
        })
        .collect()
}

/// One line as words: `line 12`, or `old line 4` for a removed one.
fn line_label(old: Option<u32>, new: Option<u32>) -> Option<String> {
    match (new, old) {
        (Some(n), _) => Some(format!("line {n}")),
        (None, Some(n)) => Some(format!("old line {n}")),
        (None, None) => None,
    }
}

/// The lines a comment covers, from `start` (when it has several) to
/// `end`, each as `(old, new)`: `line 12`, `lines 12–18`, `old lines 3–5`,
/// or `old line 11 to line 12` across sides.
fn lines_text(
    start: Option<(Option<u32>, Option<u32>)>,
    (old, new): (Option<u32>, Option<u32>),
) -> String {
    let Some(end) = line_label(old, new) else {
        return "outdated".to_owned();
    };
    let Some((start_old, start_new)) = start.filter(|s| *s != (old, new)) else {
        return end;
    };
    match ((start_new, start_old), (new, old)) {
        ((Some(a), _), (Some(b), _)) => format!("lines {a}–{b}"),
        ((None, Some(a)), (None, Some(b))) => format!("old lines {a}–{b}"),
        _ => match line_label(start_old, start_new) {
            Some(first) => format!("{first} to {end}"),
            None => end,
        },
    }
}

/// The lines a new comment is on, as [`lines_text`] puts them.
fn target_lines_text(target: &LineTarget) -> String {
    lines_text(
        target.start.map(|s| (s.old_line, s.new_line)),
        (target.old_line, target.new_line),
    )
}

/// The lines a line comment is on, as [`lines_text`] puts them.
fn comment_lines_text(comment: &LineComment) -> String {
    let start = match (comment.start_line, comment.old_start_line) {
        (Some(n), _) => Some((None, Some(n))),
        (None, Some(n)) => Some((Some(n), None)),
        (None, None) => None,
    };
    lines_text(start, (comment.old_line, comment.line))
}

/// What a held-back line comment's card says beside its badge.
fn draft_note(target: &LineTarget, stale: bool) -> String {
    let note = if stale {
        "Written on an older commit · Not sent"
    } else {
        "Sent with your review"
    };
    match target.start {
        Some(_) => format!("{} · {note}", capitalize(&target_lines_text(target))),
        None => note.to_owned(),
    }
}

/// `text` with its first letter in capitals, for the start of a label.
fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// What the Files tab needs of a changed file that would otherwise be
/// worked out again on every frame, from its whole diff: worked out once
/// when the files load.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileFacts {
    /// The file's viewed mark: see [`ReviewProgress::mark`].
    mark: String,
    /// Lines in its diff.
    lines: usize,
    /// The old and new line numbers of the diff lines shown, up to
    /// [`PATCH_LINES`].
    numbers: Vec<(Option<u32>, Option<u32>)>,
}

impl FileFacts {
    fn new(file: &ChangedFile) -> Self {
        let patch = file.patch.as_deref().unwrap_or_default();
        Self {
            mark: ReviewProgress::mark(file),
            lines: patch.lines().count(),
            numbers: line_numbers_iter(patch).take(PATCH_LINES).collect(),
        }
    }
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

    /// The loaded items the list shows under the current filter.
    #[must_use]
    pub fn shown(&self) -> Vec<&Item> {
        if self.list.stale {
            let me = self.me();
            return self
                .items
                .iter()
                .filter(|item| involves_me(item, me, self.involves))
                .filter(|item| self.matches_filter(item))
                .collect();
        }
        self.list.shown.iter().map(|&i| &self.items[i]).collect()
    }

    /// Shows only the loaded items that match `query` (see
    /// [`matches_query`]), and once typing pauses, searches the host for
    /// more: see [`search`].
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim();
        if query == self.query {
            return;
        }
        query.clone_into(&mut self.query);
        self.relist();
        self.search_host(true, cx);
        cx.notify();
    }

    /// Shows everyone's items, only the account's own, or the pull requests
    /// it is asked to review.
    pub fn set_involves(&mut self, involves: Involves, cx: &mut Context<Self>) {
        self.involves = involves;
        self.relist();
        cx.notify();
    }

    /// Whether the list holds item `number`.
    #[must_use]
    pub fn lists(&self, number: u64) -> bool {
        self.items.iter().any(|item| item.number == number)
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

    /// Reads an image a comment shows through the provider, which reads
    /// only the host's own.
    fn image_fetch(view: &Entity<Self>) -> crate::markdown_images::Fetch {
        let view = view.downgrade();
        Arc::new(move |url, cx| {
            let (target, api, provider) = view.upgrade()?.read(cx).session().ok()?;
            let url = url.to_owned();
            Some(Box::pin(async move {
                provider
                    .fetch_image(&api, &target.full_name, &url)
                    .await
                    .map_err(|error| error.to_string())
            }))
        })
    }

    /// Markdown from the host, with its `#12` references, and links to
    /// the repository's pull requests and issues, opening in Bonsai.
    fn rich_text(view: &Entity<Self>, id: SharedString, body: &str, cx: &App) -> AnyElement {
        let this = view.read(cx);
        let images = crate::markdown_images::images(Self::image_fetch(view));
        let Some(home) = this.reference_home() else {
            return markdown(id, body.to_owned(), cx)
                .plugin(images)
                .into_any_element();
        };
        let open = view.clone();
        let text = match this.provider_kind() {
            // `#12` is a work item, which Issues shows.
            Some(ProviderKind::AzureDevOps) => link_work_items(body, &home),
            // Uploads are linked from the project's page.
            Some(ProviderKind::GitLab) => link_references(
                &crate::markdown_images::absolute_uploads(body, &home),
                &home,
                true,
            ),
            _ => link_references(body, &home, false),
        };
        markdown(id, text, cx)
            .plugin(images)
            .on_link_click(move |url, _, _, cx| match reference_in(url, &home) {
                Some((number, pull)) => open.update(cx, |_, cx| {
                    cx.emit(HostedEvent::ShowReference { number, pull });
                }),
                None => cx.open_url(url),
            })
            .into_any_element()
    }

    /// Which states the list shows.
    #[must_use]
    pub fn filter(&self) -> StateFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: StateFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.restart_list(cx);
        }
    }

    /// Reads the list again, and the shown item's conversation, files and
    /// commits with it, keeping what shows until the answers are in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.forget_code_owners();
        self.refresh(false, cx);
    }

    /// Has `CODEOWNERS` read again when files next load.
    fn forget_code_owners(&mut self) {
        self.code_owners_reads += 1;
    }

    /// Reads the list from its start, for another filter or repository:
    /// the rows shown no longer belong.
    fn restart_list(&mut self, cx: &mut Context<Self>) {
        if let Some(number) = self.selected {
            self.refresh_readiness(number, cx);
        }
        self.items.clear();
        self.kept_shown = None;
        self.relist();
        self.next = None;
        self.fetch(None, cx);
        self.search_host(false, cx);
    }

    /// Reads the next page: of the host search while the filter searches
    /// the host, otherwise of the list.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.pages_search() {
            self.load_more_found(cx);
        } else if let Some(next) = self.next.take() {
            self.fetch(Some(next), cx);
        }
    }

    /// Selects item `number`. One the list doesn't hold, such as a closed
    /// issue under Open, has the list show every state to find it.
    pub fn select(&mut self, number: u64, cx: &mut Context<Self>) {
        self.selected = Some(number);
        self.readiness.remove(&number);
        self.reviewer_states.remove(&number);
        if self.dismissing.as_ref().is_some_and(|d| d.number != number) {
            self.dismissing = None;
        }
        let listed = self.items.iter().any(|item| item.number == number);
        self.seeking = (!listed).then_some(number);
        if !listed && !self.loading {
            self.seek(cx);
        }
        cx.notify();
    }

    /// Widens the list to every state when the item being looked for
    /// isn't in it.
    fn seek(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.seeking else {
            return;
        };
        if self.items.iter().any(|item| item.number == number) || self.filter == StateFilter::All {
            self.seeking = None;
        } else {
            self.set_filter(StateFilter::All, cx);
        }
    }

    /// The selected item's comments, if they have been asked for.
    #[must_use]
    pub fn conversation(&self, number: u64) -> Option<&Conversation> {
        self.conversations.get(&number)
    }

    /// A pull request's changed files, if they have been asked for.
    #[must_use]
    pub fn files(&self, number: u64) -> Option<&Files> {
        self.files.get(&number)
    }

    #[must_use]
    pub fn showing_files(&self) -> bool {
        self.section == DetailSection::Files
    }

    #[must_use]
    pub fn section(&self) -> DetailSection {
        self.section
    }

    /// Shows the selected pull request's changed files, or its conversation.
    pub fn show_files(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_section(
            if show {
                DetailSection::Files
            } else {
                DetailSection::Conversation
            },
            cx,
        );
    }

    /// Shows the selected pull request's conversation, commits or files.
    pub fn show_section(&mut self, section: DetailSection, cx: &mut Context<Self>) {
        self.section = section;
        self.load_files(cx);
        self.load_commits(cx);
        cx.notify();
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

    /// Loads the selected item's comments the first time it is shown.
    pub fn load_conversation(&mut self, cx: &mut Context<Self>) {
        self.complete_selected(cx);
        self.load_merge_preview(cx);
        self.load_checks(cx);
        self.load_readiness(cx);
        self.load_files(cx);
        self.load_commits(cx);
        self.load_candidates(cx);
        self.load_teams(cx);
        self.load_reviewer_states(cx);
        self.load_milestones(cx);
        self.load_events(cx);
        let Some(number) = self.selected else {
            return;
        };
        let Some(item) = self.selected() else {
            return;
        };
        let stamp = self.stamp(item);
        if self.conversations.contains_key(&number)
            && self.is_fresh(number, fresh::Part::Conversation, &stamp)
        {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.conversations
                    .insert(number, Conversation::Failed(error));
                return;
            }
        };
        self.reading(number, fresh::Part::Conversation, stamp.clone());
        // The conversation shown stays until the new one is in.
        if !matches!(
            self.conversations.get(&number),
            Some(Conversation::Loaded(_))
        ) {
            self.conversations.insert(number, Conversation::Loading);
        }
        let kind = self.item_kind();
        let edits = self.edits;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .comments(&api, &target.full_name, kind, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Conversation, &stamp) {
                    return;
                }
                if this.edits != edits {
                    // Asked before a comment was sent or changed here, so
                    // it may lack it: read again.
                    this.invalidate(number, fresh::Part::Conversation);
                    cx.notify();
                    return;
                }
                if result.is_err()
                    && matches!(
                        this.conversations.get(&number),
                        Some(Conversation::Loaded(_))
                    )
                {
                    return;
                }
                this.conversations.insert(
                    number,
                    match result {
                        Ok(comments) => Conversation::Loaded(comments),
                        Err(error) => Conversation::Failed(error.to_string().into()),
                    },
                );
                cx.notify();
            });
        }));
    }

    /// Who `CODEOWNERS` says owns `path`, joined for showing.
    #[must_use]
    pub fn file_owners(&self, path: &str) -> Option<String> {
        let owners = self.code_owners.as_ref()?.owners(path);
        (!owners.is_empty()).then(|| owners.join(" "))
    }

    /// The selected item's events besides comments, once read.
    #[must_use]
    pub fn events(&self, number: u64) -> &[TimelineEvent] {
        self.events
            .get(&number)
            .and_then(|(_, events)| events.as_deref())
            .unwrap_or_default()
    }

    /// Reads the selected item's events the first time it is shown, and
    /// again once the host says it changed.
    fn load_events(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let stamp = format!("{} {}", item.updated_at, self.freshness);
        if self
            .events
            .get(&number)
            .is_some_and(|(read, _)| *read == stamp)
        {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        let kind = self.item_kind();
        let kept = self.events.remove(&number).and_then(|(_, events)| events);
        self.events.insert(number, (stamp.clone(), kept));
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.events(&api, &target.full_name, kind, number).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .events
                    .get(&number)
                    .is_some_and(|(read, _)| *read == stamp)
                {
                    this.events
                        .insert(number, (stamp, Some(result.unwrap_or_default())));
                    cx.notify();
                }
            });
        }));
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

    /// Whether `comment` is this account's own and can be edited and
    /// deleted from here.
    #[must_use]
    pub fn can_edit_comment(&self, comment: &Comment) -> bool {
        !comment.id.is_empty()
            && self
                .me()
                .is_some_and(|me| comment.author.username.eq_ignore_ascii_case(me))
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_edit_comments())
    }

    /// Whether reactions can be left on `comment` from here.
    #[must_use]
    pub fn can_react(&self, comment: &Comment) -> bool {
        !comment.id.is_empty()
            && self.me().is_some()
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_react())
    }

    /// Opens or closes the reaction picker on the comment with `id`.
    pub fn pick_reaction(&mut self, id: &str, cx: &mut Context<Self>) {
        self.picking_reaction = if self.picking_reaction.as_deref() == Some(id) {
            None
        } else {
            Some(id.to_owned())
        };
        cx.notify();
    }

    /// Leaves `content` on the selected item's comment with `id`, or takes
    /// it back if it is already yours.
    pub fn toggle_reaction(&mut self, id: &str, content: &str, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        if self.reacting.is_some() {
            return;
        }
        let Some(me) = self.me().map(str::to_owned) else {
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
        let kind = self.item_kind();
        let id = id.to_owned();
        let content = content.to_owned();
        self.reacting = Some(id.clone());
        self.picking_reaction = None;
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .toggle_reaction(&api, &target.full_name, kind, number, &id, &content, &me)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.reacting = None;
                match result {
                    Ok(added) => {
                        let key = (id.clone(), content.clone());
                        if added {
                            this.my_reactions.insert(key);
                        } else {
                            this.my_reactions.remove(&key);
                        }
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                            && let Some(comment) = comments.iter_mut().find(|c| c.id == id)
                        {
                            count_reaction(&mut comment.reactions, &content, added);
                        }
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't react: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether `content` on the comment with `id` was left from here.
    #[must_use]
    pub fn reacted(&self, id: &str, content: &str) -> bool {
        self.my_reactions
            .contains(&(id.to_owned(), content.to_owned()))
    }

    /// The comment being edited, and its editor.
    #[must_use]
    pub fn comment_edit(&self) -> Option<(&str, &Entity<TextareaState>)> {
        self.comment_edit
            .as_ref()
            .map(|(_, id, editor)| (id.as_str(), editor))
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

    /// The comment with `id` on item `number`, and whether it is a line
    /// comment rather than one in the conversation.
    fn find_comment(&self, number: u64, id: &str) -> Option<(&Comment, bool)> {
        if let Some(Conversation::Loaded(comments)) = self.conversations.get(&number)
            && let Some(comment) = comments.iter().find(|c| c.id == id)
        {
            return Some((comment, false));
        }
        self.line_comments(number)
            .iter()
            .find(|c| c.comment.id == id)
            .map(|c| (&c.comment, true))
    }

    /// Opens the comment with `id` on the selected item, in its
    /// conversation or on its lines, for editing.
    pub fn edit_comment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some((comment, _)) = self.find_comment(number, id) else {
            return;
        };
        let body = comment.body.clone();
        let editor = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).rows(4);
            input.set_value(body, window, cx);
            input
        });
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        editor.update(cx, |input, cx| input.focus(window, cx));
        self.comment_edit = Some((number, id.to_owned(), editor));
        self.confirm_delete_comment = None;
        cx.notify();
    }

    pub fn cancel_comment_edit(&mut self, cx: &mut Context<Self>) {
        self.comment_edit = None;
        cx.notify();
    }

    /// Saves the edited comment's new text.
    pub fn save_comment_edit(&mut self, cx: &mut Context<Self>) {
        let Some((number, id, editor)) = self.comment_edit.clone() else {
            return;
        };
        let body = editor.read(cx).value().trim().to_owned();
        if body.is_empty() || self.saving_comment.is_some() {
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
        let kind = self.item_kind();
        let line = self.find_comment(number, &id).is_some_and(|(_, line)| line);
        self.saving_comment = Some(id.clone());
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = if line {
                provider
                    .edit_line_comment(&api, &target.full_name, number, &id, &body)
                    .await
            } else {
                provider
                    .edit_comment(&api, &target.full_name, kind, number, &id, &body)
                    .await
            };
            let _ = this.update(cx, |this, cx| {
                this.saving_comment = None;
                match result {
                    Ok(()) => {
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                            && let Some(comment) = comments.iter_mut().find(|c| c.id == id)
                        {
                            comment.body.clone_from(&body);
                        }
                        if line
                            && let Some(comment) = this
                                .line_comments
                                .entry(number)
                                .or_default()
                                .iter_mut()
                                .find(|c| c.comment.id == id)
                        {
                            comment.comment.body = body;
                        }
                        this.comment_edit = None;
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't save the comment: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Asks to confirm deleting the comment with `id`, or stops asking with
    /// `None`.
    pub fn confirm_delete_comment(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        self.confirm_delete_comment = id.zip(self.selected).map(|(id, n)| (n, id.to_owned()));
        cx.notify();
    }

    /// The comment waiting for its deletion to be confirmed.
    #[must_use]
    pub fn confirming_delete_comment(&self) -> Option<&str> {
        self.confirm_delete_comment
            .as_ref()
            .map(|(_, id)| id.as_str())
    }

    /// Deletes the comment whose deletion was confirmed.
    pub fn delete_comment(&mut self, cx: &mut Context<Self>) {
        let Some((number, id)) = self.confirm_delete_comment.clone() else {
            return;
        };
        if self.saving_comment.is_some() {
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
        let kind = self.item_kind();
        let line = self.find_comment(number, &id).is_some_and(|(_, line)| line);
        self.saving_comment = Some(id.clone());
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = if line {
                provider
                    .delete_line_comment(&api, &target.full_name, number, &id)
                    .await
            } else {
                provider
                    .delete_comment(&api, &target.full_name, kind, number, &id)
                    .await
            };
            let _ = this.update(cx, |this, cx| {
                this.saving_comment = None;
                this.confirm_delete_comment = None;
                match result {
                    Ok(()) if line => {
                        this.edits += 1;
                        if let Some(comments) = this.line_comments.get_mut(&number) {
                            comments.retain(|c| c.comment.id != id);
                        }
                    }
                    Ok(()) => {
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                        {
                            comments.retain(|c| c.id != id);
                        }
                        if let Some(item) = this.item_mut(number) {
                            item.comments = item.comments.map(|n| n.saturating_sub(1));
                        }
                    }
                    Err(error) => {
                        this.action_error = Some((
                            number,
                            format!("Couldn't delete the comment: {error}").into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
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

    /// The new comment's editor.
    #[must_use]
    pub fn composer(&self) -> Option<&Entity<TextareaState>> {
        self.composer.as_ref()
    }

    fn ensure_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let hint = search_hint(self.kind, self.provider_kind());
        if let Some(search) = &self.search {
            // The host is known only once the account is.
            if self.search_hint != hint {
                self.search_hint = hint;
                search.update(cx, |search, cx| search.set_placeholder(hint, window, cx));
            }
            return search.clone();
        }
        self.search_hint = hint;
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = search.read(cx).value().to_string();
                this.set_query(&text, cx);
            }
        })
        .detach();
        self.search = Some(search.clone());
        search
    }

    fn ensure_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_none() {
            let comment_box = cx.new(|cx| {
                let mut state = ComposerState::new(12, window, cx);
                state.set_placeholder("Leave a comment (Markdown)", window, cx);
                state.set_triggers(['@', '#'], cx);
                state.set_submit_on_enter(false);
                state
            });
            cx.subscribe(&comment_box, |this, comment_box, event, cx| match event {
                ComposerEvent::Autocomplete { trigger, query } => {
                    let suggestions = this.suggestions(*trigger, query);
                    comment_box.update(cx, |state, cx| state.set_suggestions(suggestions, cx));
                }
                ComposerEvent::Change => cx.notify(),
                _ => {}
            })
            .detach();
            // A pasted image or file is attached, where the host takes them.
            let view = cx.entity().downgrade();
            comment_box.update(cx, |state, _| {
                state.set_on_paste(move |item, window, cx| {
                    let Some(view) = view.upgrade() else {
                        return false;
                    };
                    if !view.read(cx).can_attach() {
                        return false;
                    }
                    let Some(paths) = crate::attach::pasted_files(item) else {
                        return false;
                    };
                    view.update(cx, |this, cx| this.attach_files(paths, window, cx));
                    true
                });
            });
            let composer = comment_box.read(cx).input().clone();
            cx.observe(&composer, |this, _, cx| {
                // What's written is kept on this Mac once typing pauses.
                this.keep_unsent_soon(cx);
                cx.notify();
            })
            .detach();
            self.composer = Some(composer);
            self.comment_box = Some(comment_box);
        }
        if self.line_composer.is_none() {
            let composer = cx.new(|cx| {
                // Grows to show a suggested change on several lines.
                TextareaState::new(window, cx)
                    .auto_grow(2, 12)
                    .placeholder("Leave a comment (Markdown)")
            });
            cx.observe(&composer, |_, _, cx| cx.notify()).detach();
            self.line_composer = Some(composer);
        }
    }

    /// What the comment box offers after `@` (people) or `#` (pull
    /// requests and issues in the list), best matches first.
    #[must_use]
    pub fn suggestions(&self, trigger: char, query: &str) -> Vec<ComposerSuggestion> {
        const SHOWN: usize = 8;
        let query = query.to_lowercase();
        match trigger {
            '@' => {
                let mut people: Vec<(String, Option<String>)> = Vec::new();
                let mut add = |username: &str, name: Option<&str>| {
                    if !username.is_empty()
                        && !people.iter().any(|(u, _)| u.eq_ignore_ascii_case(username))
                    {
                        people.push((username.to_owned(), name.map(str::to_owned)));
                    }
                };
                // People in this conversation first, then anyone who can be
                // asked to review or be assigned, then other authors.
                if let Some(item) = self.selected() {
                    add(&item.author.username, item.author.display_name.as_deref());
                    if let Some(Conversation::Loaded(comments)) =
                        self.conversations.get(&item.number)
                    {
                        for comment in comments {
                            add(
                                &comment.author.username,
                                comment.author.display_name.as_deref(),
                            );
                        }
                    }
                }
                if let Some(Candidates::Loaded(candidates)) = &self.candidates {
                    for person in candidates {
                        add(&person.username, person.display_name.as_deref());
                    }
                }
                for item in &self.items {
                    add(&item.author.username, item.author.display_name.as_deref());
                }
                let mut matches: Vec<(bool, ComposerSuggestion)> = people
                    .into_iter()
                    .filter_map(|(username, name)| {
                        let login = username.to_lowercase();
                        let full = name.as_deref().unwrap_or_default().to_lowercase();
                        let starts = login.starts_with(&query) || full.starts_with(&query);
                        (starts || login.contains(&query) || full.contains(&query)).then(|| {
                            let suggestion = ComposerSuggestion::new(
                                format!("@{username}"),
                                name.clone().unwrap_or_else(|| username.clone()),
                            );
                            let suggestion = if name.is_some() {
                                suggestion.description(format!("@{username}"))
                            } else {
                                suggestion
                            };
                            (starts, suggestion.icon(LucideIcon::AtSign))
                        })
                    })
                    .collect();
                // Prefix matches first, keeping the order above otherwise.
                matches.sort_by_key(|(starts, _)| !starts);
                matches.into_iter().map(|(_, s)| s).take(SHOWN).collect()
            }
            '#' => self
                .items
                .iter()
                .filter(|item| {
                    query.is_empty()
                        || item.number.to_string().starts_with(&query)
                        || item.title.to_lowercase().contains(&query)
                })
                .take(SHOWN)
                .map(|item| {
                    ComposerSuggestion::new(format!("#{}", item.number), item.title.clone())
                        .description(format!("#{}", item.number))
                        .icon(if item.pull.is_some() {
                            LucideIcon::GitPullRequest
                        } else {
                            LucideIcon::CircleDot
                        })
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Puts the selected item's unsent comment in the composer, keeping
    /// the one it held for the item it was written for.
    fn swap_unsent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_for == self.selected {
            return;
        }
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let text = composer.read(cx).value().to_string();
        let previous = self.composer_for;
        if let Some(previous) = previous {
            if text.trim().is_empty() {
                self.unsent.remove(&previous);
            } else {
                self.unsent.insert(previous, text);
            }
        }
        self.composer_for = None;
        if let Some(previous) = previous {
            // Kept now: the pause after typing no longer waits for it.
            self.keep_unsent_now(previous, cx);
        }
        let next = self
            .selected
            .and_then(|number| self.unsent.remove(&number))
            .unwrap_or_default();
        composer.update(cx, |input, cx| input.set_value(next, window, cx));
        self.composer_for = self.selected;
    }

    /// Empties the comment just sent on item `number`: the composer, or
    /// the item's unsent comment if another item was picked meanwhile.
    fn clear_sent(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_for == Some(number) {
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.set_value("", window, cx));
            }
        } else {
            self.unsent.remove(&number);
        }
        self.keep_unsent_now(number, cx);
    }

    /// Whether item `number` has a comment written but not sent, other than
    /// the one being written now.
    #[must_use]
    pub fn has_unsent(&self, number: u64) -> bool {
        self.unsent.contains_key(&number)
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

    /// Sends the composer's text as a comment on the selected item, and adds
    /// it to the conversation.
    pub fn comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(number), Some(composer)) = (self.selected, self.composer.clone()) else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() || self.posting.is_some() || self.attaching(number) > 0 {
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
        let kind = self.item_kind();
        self.posting = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .add_comment(&api, &target.full_name, kind, number, &body)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.posting = None;
                match result {
                    Ok(comment) => {
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                        {
                            comments.push(comment);
                        }
                        if let Some(item) = this.item_mut(number) {
                            item.comments = item.comments.map(|n| n + 1);
                        }
                        this.clear_sent(number, window, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether files can be attached to the selected item's comment, asked
    /// without reading the account's token, since it is shown on every
    /// frame.
    #[must_use]
    pub fn can_attach(&self) -> bool {
        let (Availability::Ready(target), Some(number)) = (&self.availability, self.selected)
        else {
            return false;
        };
        account_provider(&target.connected.account, self.env.client.clone())
            .can_upload_attachments(AttachTo::Item(self.item_kind(), number))
    }

    /// The files being attached to item `number`'s comment.
    #[must_use]
    pub fn attaching(&self, number: u64) -> usize {
        self.attaching.get(&number).copied().unwrap_or(0)
    }

    /// Asks for files to attach to the selected item's comment.
    pub fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = crate::attach::pick(cx, window, Self::attach_files);
        self.tasks.push(task);
    }

    /// Uploads files for the selected item's comment, each at the caret.
    pub fn attach_files(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(number), Some(composer)) = (self.selected, self.composer.clone()) else {
            crate::attach::discard(&paths);
            return;
        };
        if !self.can_attach() {
            crate::attach::discard(&paths);
            return;
        }
        // The composer holds this item's comment before anything goes in.
        self.swap_unsent(window, cx);
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                crate::attach::discard(&paths);
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let session = crate::attach::AttachSession {
            provider,
            api,
            full_name: target.full_name,
            to: AttachTo::Item(self.item_kind(), number),
        };
        let (tasks, error) = crate::attach::upload(
            &composer,
            session,
            paths,
            window,
            cx,
            move |this, done, window, cx| {
                this.attached(number, done, window, cx);
            },
        );
        *self.attaching.entry(number).or_default() += tasks.len();
        self.tasks.extend(tasks);
        self.action_error = error.map(|error| (number, error.into()));
        composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Puts an upload's Markdown where its placeholder is in item
    /// `number`'s comment, in the composer or set aside, or takes the
    /// placeholder out and says why it failed.
    fn attached(
        &mut self,
        number: u64,
        finished: crate::attach::Finished,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(count) = self.attaching.get_mut(&number) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.attaching.remove(&number);
            }
        }
        let with = match &finished.result {
            Ok(markdown) => markdown.clone(),
            Err(error) => {
                self.action_error = Some((number, error.clone().into()));
                String::new()
            }
        };
        let in_composer = self.composer_for == Some(number)
            && self.composer.clone().is_some_and(|composer| {
                crate::attach::finish_in(&composer, &finished.placeholder, &with, window, cx)
            });
        if !in_composer
            && let Some(text) = self.unsent.get_mut(&number)
            && let Some((next, _)) =
                crate::attach::replaced(text, &finished.placeholder, &with, 0..0)
        {
            *text = next;
            self.keep_unsent_now(number, cx);
        }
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

    /// The replies saved for reuse.
    #[must_use]
    pub fn saved_replies(&self) -> &[String] {
        &self.saved_replies.replies
    }

    fn update_replies_menu(&mut self, cx: &mut Context<Self>) {
        let items = reply_items(&self.saved_replies.replies, &cx.entity().downgrade());
        self.replies_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Saves the comment being written as a reply to reuse.
    pub fn save_reply(&mut self, cx: &mut Context<Self>) {
        let Some(composer) = &self.composer else {
            return;
        };
        let text = composer.read(cx).value().trim().to_owned();
        if text.is_empty() || self.saved_replies.replies.contains(&text) {
            return;
        }
        self.saved_replies.replies.push(text);
        self.saved_replies.save();
        self.update_replies_menu(cx);
        cx.notify();
    }

    /// Forgets the saved reply at `index`.
    pub fn remove_saved_reply(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.saved_replies.replies.len() {
            return;
        }
        self.saved_replies.replies.remove(index);
        self.saved_replies.save();
        self.update_replies_menu(cx);
        cx.notify();
    }

    /// Puts a saved reply into the comment being written, after what is
    /// there.
    pub fn insert_saved_reply(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.clone() else {
            return;
        };
        composer.update(cx, |input, cx| {
            let current = input.value().trim_end().to_owned();
            let next = if current.is_empty() {
                text.to_owned()
            } else {
                format!("{current}\n\n{text}")
            };
            input.set_value(next, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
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

    fn fetch(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        self.fetch_page(cursor, false, false, cx);
    }

    /// Reads a page of the list. The first page `replace`s the rows listed,
    /// once it's in; `quiet` keeps them, rather than an error, should it
    /// fail.
    fn fetch_page(
        &mut self,
        cursor: Option<String>,
        replace: bool,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        let first = cursor.is_none();
        self.generation += 1;
        let generation = self.generation;
        self.error = None;
        let Availability::Ready(target) = self.availability.clone() else {
            self.loading = false;
            cx.notify();
            return;
        };
        let token = match self.accounts().token(&target.connected) {
            Some(token) => token,
            None if crate::http::replaying() => Secret::new(""),
            None => {
                self.loading = false;
                self.error = Some("This account has no token. Sign in again in Accounts.".into());
                cx.notify();
                return;
            }
        };
        self.loading = true;
        let api = target.connected.api_token(&token);
        let provider = account_provider(&target.connected.account, self.env.client.clone());
        let query = ItemQuery {
            state: self.filter,
            cursor,
            search: None,
        };
        let kind = self.kind;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = match kind {
                HostedKind::PullRequests => provider
                    .pull_requests(&api, &target.full_name, &query)
                    .await
                    .map(|page| (page.items.into_iter().map(Item::from).collect(), page.next)),
                HostedKind::Issues => provider
                    .issues(&api, &target.full_name, &query)
                    .await
                    .map(|page| (page.items.into_iter().map(Item::from).collect(), page.next)),
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                if first {
                    this.listed(Instant::now());
                }
                match result {
                    Ok((items, next)) => {
                        let items: Vec<Item> = items;
                        // A later page, or a newer first one, holds the
                        // item kept listed: its row there takes over.
                        if let Some(kept) = this.kept_shown
                            && items.iter().any(|item| item.number == kept)
                        {
                            this.items.retain(|item| item.number != kept);
                            this.kept_shown = None;
                        }
                        let shown = if replace {
                            let shown = this.selected.and_then(|n| this.item(n).cloned());
                            this.keep_only_found();
                            this.kept_shown = None;
                            shown
                        } else {
                            None
                        };
                        this.add_listed(items);
                        // The item shown stays listed when the first page
                        // no longer holds it (it was on a later page, or
                        // was closed), so its detail and what is being
                        // written there don't vanish.
                        if let Some(shown) = shown
                            && !this.items.iter().any(|item| item.number == shown.number)
                        {
                            this.kept_shown = Some(shown.number);
                            this.add_listed(vec![shown]);
                        }
                        this.relist();
                        this.next = next;
                        if this.selected.is_none() {
                            this.selected = this.items.first().map(|item| item.number);
                        }
                        this.seek(cx);
                    }
                    Err(bonsai_providers::Error::NotFound) if kind == HostedKind::Issues => {
                        this.error = Some("This repository has no issue tracker.".into());
                    }
                    Err(_) if quiet && !this.items.is_empty() => {}
                    Err(error) => this.error = Some(error.to_string().into()),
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

    fn render_row(&self, item: &Item, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let selected = self.selected == Some(item.number);
        let number = item.number;
        let color = item_color(item, cx);
        let unsent = self.has_unsent(number);
        let mut meta = format!(
            "#{} · {} · {}",
            item.number,
            item.author.name(),
            when(&item.updated_at)
        );
        if let Some(comments) = item.comments.filter(|n| *n > 0) {
            let _ = write!(meta, " · {}", comment_count(comments));
        }
        if let Some(milestone) = &item.milestone {
            let _ = write!(meta, " · {}", milestone.title);
        }
        div()
            .id(("hosted.row", item.number))
            .flex()
            .items_start()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .cursor_pointer()
            .border_b_1()
            .border_color(c.border)
            .when(selected, |this| this.bg(c.accent))
            .when(!selected, |this| {
                this.hover(|this| this.bg(c.accent.opacity(0.5)))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(number, cx)))
            .child(
                div().pt(px(2.)).child(
                    lucide(item_icon(self.kind, item))
                        .size(px(16.))
                        .text_color(color),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_sm().truncate().child(item.title.clone()))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(c.muted_foreground)
                            .child(meta),
                    )
                    // A host search's result has its branches once opened.
                    .when_some(
                        item.pull.as_ref().filter(|pull| !pull.head.is_empty()),
                        |this, pull| {
                            this.child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .font_family(theme.fonts.mono.clone())
                                    .text_color(c.muted_foreground)
                                    .child(format!("{} → {}", pull.head, pull.base)),
                            )
                        },
                    ),
            )
            .when(unsent, |this| {
                this.child(
                    div()
                        .pt(px(2.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(
                            lucide(LucideIcon::PencilLine)
                                .size(px(13.))
                                .text_color(c.muted_foreground),
                        )
                        .child("Draft"),
                )
            })
    }

    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let noun = self.kind.noun();
        let (icon, title, description, accounts): (_, SharedString, SharedString, bool) =
            match &self.availability {
                Availability::NoRemote => (
                    LucideIcon::Cloud,
                    format!("No {noun} here").into(),
                    "This repository has no remote on GitHub, GitLab, Bitbucket, Gitea or Azure DevOps.".into(),
                    false,
                ),
                Availability::NoAccount(host) => (
                    LucideIcon::UserRound,
                    format!("Connect {} to see {noun}", host_name(host)).into(),
                    format!(
                        "Sign in once and Bonsai shows this repository's {noun}, with reviews, checks and merging, right here."
                    )
                    .into(),
                    true,
                ),
                Availability::Ready(_) => {
                    if let Some(error) = &self.error {
                        (
                            LucideIcon::TriangleExclamationPoint,
                            format!("Bonsai could not load the {noun}").into(),
                            error.clone(),
                            false,
                        )
                    } else if self.items.is_empty() && !self.loading {
                        (
                            state_icon(self.kind, ItemState::Open),
                            format!("No {noun}").into(),
                            match self.filter {
                                StateFilter::Open => format!("There are no open {noun}."),
                                StateFilter::Closed => format!("There are no closed {noun}."),
                                StateFilter::All => format!("This repository has no {noun} yet."),
                            }
                            .into(),
                            false,
                        )
                    } else {
                        return None;
                    }
                }
            };
        let theme = UiTheme::read(cx);
        let host = match &self.availability {
            Availability::NoAccount(host) => Some(host_name(host)),
            _ => None,
        };
        Some(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(14.))
                        .child(
                            Empty::new().w_full().max_w(px(380.)).header(
                                EmptyHeader::new()
                                    .media(
                                        EmptyMedia::new()
                                            .with_variant(EmptyMediaVariant::Icon)
                                            .child(
                                                lucide(icon)
                                                    .size(px(16.))
                                                    .text_color(theme.colors.primary),
                                            ),
                                    )
                                    .title(EmptyTitle::new().child(title))
                                    .description(EmptyDescription::new().child(description)),
                            ),
                        )
                        .when(accounts, |this| {
                            this.child(
                                Button::new("hosted.accounts")
                                    .variant(ButtonVariant::Default)
                                    .label(format!(
                                        "Connect {}…",
                                        host.unwrap_or_else(|| "an account".into())
                                    ))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(HostedEvent::ManageAccounts);
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    /// Whether the view has nothing to list until an account is added, so
    /// it can take the whole window for that.
    #[must_use]
    pub fn needs_account(&self) -> bool {
        matches!(self.availability, Availability::NoAccount(_))
    }

    /// The selected item's description and actions, for the detail pane.
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let this = view.read(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let Some(item) = this.selected().cloned() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(match this.kind {
                    HostedKind::PullRequests => "Select a pull request",
                    HostedKind::Issues => "Select an issue",
                })
                .into_any_element();
        };
        let kind = this.kind;
        let can_check_out = this.can_check_out(&item);
        let leftover = this.leftover_branch(&item, cx);
        let delete_branch = view.clone();
        let reviewers_row = Self::render_reviewers(view, this, &item, cx);
        let assignees_row = Self::render_assignees(this, &item, cx);
        let milestone_row = Self::render_milestone(this, &item, cx);
        let closes_row = Self::render_closes(view, this, &item, cx);
        let color = item_color(&item, cx);
        let web = item.web_url.clone();
        // An Azure DevOps work item's type and state lead the line, as
        // words rather than chips: only tags are chips.
        let kinds: String = item.kinds.iter().fold(String::new(), |mut line, kind| {
            let _ = write!(line, "{kind} · ");
            line
        });
        let mut meta = format!(
            "{kinds}{} opened {} · updated {}",
            item.author.name(),
            when(&item.created_at),
            when(&item.updated_at)
        );
        if let Some(comments) = item.comments {
            let _ = write!(meta, " · {}", comment_count(comments));
        }
        let mut labels = div().flex().flex_wrap().gap(px(6.));
        for (i, label) in item.labels.iter().enumerate() {
            let mut tag = Tag::new(("hosted.label", i), label.name.clone());
            if let Some(color) = label_color(label) {
                tag = tag.dot(color);
            }
            labels = labels.child(tag);
        }
        let body = if item.body.trim().is_empty() {
            div()
                .text_sm()
                .italic()
                .text_color(c.muted_foreground)
                .child("No description.")
                .into_any_element()
        } else {
            Self::rich_text(
                view,
                SharedString::from(format!("hosted.body.{}", item.number)),
                &item.body,
                cx,
            )
        };
        let editor = this
            .editing
            .as_ref()
            .filter(|e| e.number == item.number)
            .map(|editing| Self::render_editor(view, this, editing, &item, cx));
        let editing = editor.is_some();
        let edit = view.clone();
        let check_out = view.clone();
        let in_worktree = view.clone();
        let start_branch = view.clone();
        let toggle = view.clone();
        let can_change_state = this.can_change_state(&item);
        let changing_state = this.changing_state == Some(item.number);
        let noun = match kind {
            HostedKind::PullRequests => "Pull Request",
            HostedKind::Issues => "Issue",
        };
        let can_close_not_planned = this.can_close_not_planned(&item);
        let not_planned = view.clone();
        let toggle_label = match (item.state.is_open(), changing_state) {
            (true, false) => format!("Close {noun}"),
            (true, true) => "Closing…".to_owned(),
            (false, false) => format!("Reopen {noun}"),
            (false, true) => "Reopening…".to_owned(),
        };
        let posting = this.posting == Some(item.number);
        let reviewable = item.pull.is_some() && item.state.is_open();
        let reviewing = this.reviewing == Some(item.number);
        let can_request_changes = this.can_request_changes();
        let reviewed = this.reviewed(item.number);
        let pending = this.current_drafts(item.number).len();
        let can_attach = this.can_attach();
        let attaching = this.attaching(item.number);
        let reply = this.composer.clone().map(|composer| {
            let empty = composer.read(cx).value().trim().is_empty() || attaching > 0;
            let attach = view.clone();
            let send = view.clone();
            let approve = view.clone();
            let request = view.clone();
            let style = theme.clone();
            let buttons = div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    Menu::new(&this.replies_menu, "Saved replies")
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
                            lucide(LucideIcon::MessageSquareText)
                                .size(px(14.))
                                .text_color(c.muted_foreground),
                        ),
                )
                .when(can_attach, |this| {
                    this.child(crate::attach::button(
                        "hosted.attach",
                        attaching,
                        move |_, window, cx| {
                            attach.update(cx, |this, cx| this.pick_attachments(window, cx));
                        },
                        cx,
                    ))
                })
                .child(div().flex_1())
                .when(reviewable, |this| {
                    this.when(can_request_changes, |this| {
                        this.child(
                            Button::new("hosted.request-changes")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label("Request Changes")
                                .disabled(empty || reviewing)
                                .on_click(move |_, window, cx| {
                                    request.update(cx, |this, cx| {
                                        this.review(Verdict::RequestChanges, window, cx);
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new("hosted.approve")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Check)
                                    .size(px(14.))
                                    .text_color(c.success),
                            )
                            .label(if reviewing { "Sending…" } else { "Approve" })
                            .disabled(reviewing || attaching > 0)
                            .on_click(move |_, window, cx| {
                                approve.update(cx, |this, cx| {
                                    this.review(Verdict::Approve, window, cx);
                                });
                            }),
                    )
                })
                .child(
                    Button::new("hosted.comment")
                        .size(ButtonSize::Sm)
                        .label(if posting { "Commenting…" } else { "Comment" })
                        .disabled(empty || posting)
                        .on_click(move |_, window, cx| {
                            send.update(cx, |this, cx| this.comment(window, cx));
                        }),
                );
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .when_some(reviewed, |this, verdict| {
                    let (icon, color, text) = match verdict {
                        Verdict::Approve => (
                            LucideIcon::CircleCheck,
                            c.success,
                            "You approved this pull request.",
                        ),
                        Verdict::RequestChanges => {
                            (LucideIcon::CircleExclamationPoint, c.warning, "You asked for changes.")
                        }
                    };
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .child(lucide(icon).size(px(14.)).text_color(color))
                            .child(text),
                    )
                })
                .when(reviewable && pending > 0, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::MessageSquareMore)
                                    .size(px(14.))
                                    .text_color(c.warning),
                            )
                            .child(if pending == 1 {
                                "Your 1 pending line comment is sent with Approve or Request Changes."
                                    .to_owned()
                            } else {
                                format!(
                                    "Your {pending} pending line comments are sent with Approve or Request Changes."
                                )
                            }),
                    )
                })
                .when_some(this.comment_box.clone(), |this, comment_box| {
                    let composer = div()
                        .id("hosted.comment-box")
                        .child(Composer::new(&comment_box).min_h(px(76.)));
                    // Files dropped on it are attached.
                    this.child(if can_attach {
                        let drop = view.clone();
                        composer.on_drop(move |paths: &ExternalPaths, window, cx| {
                            let paths = paths.paths().to_vec();
                            drop.update(cx, |this, cx| this.attach_files(paths, window, cx));
                        })
                    } else {
                        composer
                    })
                })
                .when(this.comment_box.is_none(), |this| {
                    this.child(Textarea::new(&composer).aria_label("New comment"))
                })
                .child(buttons)
        });
        let can_rerun = this.can_rerun_checks();
        let this_rerunning = this.rerunning == Some(item.number);
        let rerun_icon = c.foreground;
        let checks_box = match this.checks(item.number) {
            Some(Checks::Loaded(checks)) if !checks.is_empty() => {
                let (state, summary) = checks_summary(checks);
                let mut list = div()
                    .flex()
                    .flex_col()
                    .p(px(10.))
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(
                                lucide(check_icon(state))
                                    .size(px(16.))
                                    .text_color(check_color(state, cx)),
                            )
                            .child(div().flex_1().child(summary))
                            .when(state == CheckState::Failure && can_rerun, |this| {
                                let rerunning = this_rerunning;
                                this.child(
                                    Button::new("hosted.checks.rerun")
                                        .child(
                                            lucide(LucideIcon::RotateCcw)
                                                .size(px(13.))
                                                .text_color(rerun_icon),
                                        )
                                        .label(if rerunning {
                                            "Starting…"
                                        } else {
                                            "Re-run Failed Jobs"
                                        })
                                        .size(ButtonSize::Sm)
                                        .variant(ButtonVariant::Outline)
                                        .disabled(rerunning)
                                        .on_click({
                                            let view = view.clone();
                                            move |_, _, cx| {
                                                view.update(cx, Self::rerun_failed_checks);
                                            }
                                        }),
                                )
                            }),
                    );
                for (i, check) in checks.iter().enumerate() {
                    let url = check.url.clone();
                    list = list.child(
                        div()
                            .id(("hosted.check", i))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .pl(px(24.))
                            .text_xs()
                            .when(url.is_some(), gpui_kit::Styled::cursor_pointer)
                            .on_click(move |_, _, cx| {
                                if let Some(url) = &url {
                                    cx.open_url(url);
                                }
                            })
                            .child(
                                lucide(check_icon(check.state))
                                    .size(px(12.))
                                    .text_color(check_color(check.state, cx)),
                            )
                            .child(check.name.clone()),
                    );
                }
                Some(list.into_any_element())
            }
            Some(Checks::Failed(error)) => Some(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!("Couldn't load checks: {error}"))
                    .into_any_element(),
            ),
            _ => None,
        };
        let can_set_draft = item.pull.is_some() && this.can_set_draft();
        let drafting = this.drafting == Some(item.number);
        let draft_row = (can_set_draft && item.state == ItemState::Draft).then(|| {
            let ready = view.clone();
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
                    lucide(LucideIcon::GitPullRequestDraft)
                        .size(px(16.))
                        .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .child("This pull request is still a draft."),
                )
                .child(
                    Button::new("hosted.ready")
                        .size(ButtonSize::Sm)
                        .label(if drafting {
                            "Marking…"
                        } else {
                            "Ready for Review"
                        })
                        .disabled(drafting)
                        .on_click(move |_, _, cx| {
                            ready.update(cx, |this, cx| this.set_draft(false, cx));
                        }),
                )
        });
        let to_draft = view.clone();
        let mergeable = item.pull.is_some() && item.state == ItemState::Open;
        let base_menu = (mergeable && this.session().is_ok()).then(|| this.base_menu.clone());
        let setting_base = this.setting_base();
        let merging = this.merging == Some(item.number);
        let merge_method = this.merge_method;
        let action_error = this
            .action_error
            .as_ref()
            .filter(|(n, _)| *n == item.number)
            .map(|(_, e)| e.clone());
        let base = item.pull.as_ref().map_or("", |p| p.base.as_str());
        let preview = this.merge_preview();
        let conflicts = preview.map_or(&[][..], |p| p.conflicts.as_slice());
        let behind = preview.map_or(0, |p| p.behind);
        let auto_merge = item.pull.as_ref().is_some_and(|p| p.auto_merge);
        let checks_pending = matches!(
            this.checks(item.number),
            Some(Checks::Loaded(checks))
                if !checks.is_empty() && checks_summary(checks).0 != CheckState::Success
        );
        let can_auto_merge = this.can_auto_merge();
        let setting_auto_merge = this.setting_auto_merge == Some(item.number);
        let (merge_note, merge_color): (SharedString, _) = if auto_merge {
            ("Merges on its own once its checks pass".into(), c.success)
        } else if conflicts.is_empty() {
            match this.checks(item.number) {
                Some(Checks::Loaded(checks)) if !checks.is_empty() => {
                    match checks_summary(checks).0 {
                        CheckState::Failure => ("Some checks failed".into(), c.destructive),
                        CheckState::Pending => ("Checks are still running".into(), c.warning),
                        _ => ("Ready to merge".into(), c.success),
                    }
                }
                _ => ("Ready to merge".into(), c.success),
            }
        } else {
            (conflict_note(conflicts, base).into(), c.destructive)
        };
        // The host's own reasons it won't merge yet, when it gives them.
        let readiness = this.merge_readiness(item.number).cloned();
        let (merge_note, merge_color) = match readiness.as_ref().and_then(merge_blockers::summary) {
            Some(note) if !auto_merge => (note.into(), c.warning),
            _ => (merge_note, merge_color),
        };
        let host_says_behind = readiness
            .as_ref()
            .is_some_and(|r| r.blockers.contains(&bonsai_providers::MergeBlocker::Behind));
        let queue_label = readiness
            .as_ref()
            .and_then(|r| merge_blockers::queue_label(r, merging));
        let queued = readiness
            .as_ref()
            .and_then(|r| r.merge_queue.as_ref())
            .is_some_and(|q| q.position.is_some());
        let blocked_count = readiness.as_ref().map_or(0, merge_blockers::blocking_count);
        let blocked_tip = merge_blockers::blocked_tip(blocked_count);
        let blocked = readiness.as_ref().is_some_and(merge_blockers::blocks_merge);
        let admin_label = readiness.as_ref().and_then(merge_blockers::admin_label);
        let offers_auto_merge =
            merge_blockers::offers_auto_merge(readiness.as_ref(), checks_pending);
        let is_queue = queue_label.is_some();
        let blockers_box = merge_blockers::render(view, &item, cx);
        // A merge queue takes neither a commit message nor a branch to
        // delete: it merges as the repository says.
        let merge_options =
            (mergeable && !is_queue).then(|| merge_options::render(view, &item, cx));
        let merged_here = merge_options::render_merged_here(view, &item, cx);
        let updating_branch = this.updating_branch == Some(item.number);
        let can_update_branch = this.can_update_branch();
        let behind_row =
            (item.state == ItemState::Open && behind > 0 && !host_says_behind).then(|| {
                let on_update = view.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .child(
                        lucide(LucideIcon::GitBranch)
                            .size(px(16.))
                            .text_color(c.warning),
                    )
                    .child(div().flex_1().text_sm().child(behind_note(behind, base)))
                    .when(can_update_branch, |this| {
                        this.child(
                            Button::new("hosted.update-branch")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label(if updating_branch {
                                    "Updating…"
                                } else {
                                    "Update Branch"
                                })
                                .disabled(updating_branch)
                                .on_click(move |_, _, cx| {
                                    on_update.update(cx, Self::update_branch);
                                }),
                        )
                    })
            });
        let merge_row = mergeable.then(|| {
            let selected = MERGE_METHODS
                .iter()
                .position(|(m, _, _)| *m == merge_method)
                .map(|i| SharedString::from(i.to_string()));
            let mut group = ToggleGroup::new("hosted.merge-method")
                .aria_label("How to merge")
                .segmented(true)
                .value(selected);
            for (i, (_, short, _)) in MERGE_METHODS.iter().enumerate() {
                group = group.item(
                    ToggleGroupItem::new(
                        SharedString::from(format!("hosted.merge-method.{i}")),
                        i.to_string(),
                    )
                    .aria_label(*short)
                    .child(div().text_xs().child(*short)),
                );
            }
            let on_method = view.clone();
            let group = group.on_change(move |next, window, cx| {
                if let Some((method, _, _)) = next
                    .first()
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| MERGE_METHODS.get(i))
                {
                    on_method.update(cx, |this, cx| {
                        this.set_merge_method(*method, cx);
                        this.refill_merge_message(window, cx);
                    });
                }
            });
            let label = admin_label.unwrap_or_else(|| {
                MERGE_METHODS
                    .iter()
                    .find(|(m, _, _)| *m == merge_method)
                    .map_or("Merge Pull Request", |(_, _, label)| label)
            });
            let on_merge = view.clone();
            // Merging can't work while the box above lists anything to do,
            // unless the host lets this viewer past it, so the button says
            // so instead of inviting a click that fails.
            let merge_button = match queue_label {
                Some(queue_label) => Button::new("hosted.enqueue")
                    .size(ButtonSize::Sm)
                    .label(queue_label)
                    .disabled(merging || queued),
                None => Button::new("hosted.merge")
                    .size(ButtonSize::Sm)
                    .label(if merging { "Merging…" } else { label })
                    .disabled(merging),
            };
            let merge_button = if blocked {
                let theme = theme.clone();
                merge_button
                    .aria_label(format!("{label}, unavailable: {blocked_tip}"))
                    .style_with(move |button| {
                        crate::ui::inactive_primary(button, ButtonSize::Sm, &theme)
                    })
                    .into_any_element()
            } else if is_queue {
                merge_button
                    .on_click(move |_, _, cx| on_merge.update(cx, Self::enqueue))
                    .into_any_element()
            } else {
                merge_button
                    .on_click(move |_, _, cx| on_merge.update(cx, Self::merge))
                    .into_any_element()
            };
            let merge_button =
                div()
                    .id("hosted.merge.tip")
                    .child(merge_button)
                    .when(blocked, |this| {
                        let tip = SharedString::from(blocked_tip.clone());
                        this.tooltip(move |_, cx| crate::ui::tooltip::text_tooltip(tip.clone(), cx))
                    });
            // Checks or reviews still to come: the host can merge it once
            // they do. While merging itself can't, this is the box's primary.
            let auto_button = (can_auto_merge && (auto_merge || offers_auto_merge)).then(|| {
                let on_auto = view.clone();
                Button::new("hosted.auto-merge")
                    .when(!blocked || auto_merge, |b| {
                        b.variant(ButtonVariant::Outline)
                    })
                    .size(ButtonSize::Sm)
                    .label(match (setting_auto_merge, auto_merge) {
                        (true, _) => "Saving…",
                        (false, true) => "Cancel Auto-Merge",
                        (false, false) => "Merge When Checks Pass",
                    })
                    .disabled(setting_auto_merge)
                    .on_click(move |_, _, cx| {
                        on_auto.update(cx, |this, cx| this.set_auto_merge(!auto_merge, cx));
                    })
            });
            // One layout for every pull request: what's going on at the
            // left, the actions at the right, and under it when it's narrow.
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
                    div()
                        .flex_1()
                        .min_w(px(200.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            lucide(LucideIcon::GitMerge)
                                .size(px(16.))
                                .text_color(merge_color),
                        )
                        .child(
                            div()
                                .id("hosted.merge-note")
                                .flex_1()
                                .text_sm()
                                .child(merge_note)
                                .when(!conflicts.is_empty(), |this| {
                                    let list = SharedString::from(conflicts.join("\n"));
                                    this.tooltip(move |_, cx| {
                                        crate::ui::tooltip::text_tooltip(list.clone(), cx)
                                    })
                                }),
                        ),
                )
                .child(
                    div()
                        .ml_auto()
                        .max_w_full()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .items_center()
                        .gap(px(8.))
                        .children(auto_button)
                        // A merge queue merges the way its branch says to.
                        .when(!is_queue, |row| row.child(group))
                        .child(merge_button),
                )
                .children(merge_options)
        });
        let conversation = match this.conversation(item.number) {
            None | Some(Conversation::Loading) => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Loading comments…")
                .into_any_element(),
            Some(Conversation::Failed(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Conversation::Loaded(comments))
                if comments.is_empty() && this.events(item.number).is_empty() =>
            {
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No comments yet.")
                    .into_any_element()
            }
            Some(Conversation::Loaded(comments)) => {
                let mut list = div().flex().flex_col().gap(px(10.));
                for entry in timeline(comments, this.events(item.number)) {
                    list = list.child(match entry {
                        Entry::Comment(i, comment) => {
                            Self::render_comment(view, this, item.number, i, comment, cx)
                        }
                        Entry::Event(event) => Self::render_event(event, cx),
                    });
                }
                list.into_any_element()
            }
        };
        let section = if item.pull.is_some() {
            this.section
        } else {
            DetailSection::Conversation
        };
        let files = match section {
            DetailSection::Files => Self::render_files(view, item.number, cx),
            DetailSection::Commits => Self::render_commits(view, item.number, cx),
            DetailSection::Conversation => div().into_any_element(),
        };
        let section_switch = if item.pull.is_some() {
            let count = match this.files(item.number) {
                Some(Files::Loaded(files)) => format!("Files ({})", files.len()),
                _ => "Files".to_owned(),
            };
            let commit_count = match this.commits(item.number) {
                Some(Commits::Loaded(commits)) => format!("Commits ({})", commits.len()),
                _ => "Commits".to_owned(),
            };
            let on_switch = view.clone();
            div()
                .pt(px(6.))
                .flex()
                .child(
                    ToggleGroup::new("hosted.section")
                        .aria_label("Show")
                        .segmented(true)
                        .value(Some(SharedString::from(section.key())))
                        .item(
                            ToggleGroupItem::new("hosted.section.conversation", "conversation")
                                .aria_label("Conversation")
                                .child(div().text_xs().child("Conversation")),
                        )
                        .item(
                            ToggleGroupItem::new("hosted.section.commits", "commits")
                                .aria_label("Commits")
                                .child(div().text_xs().child(commit_count)),
                        )
                        .item(
                            ToggleGroupItem::new("hosted.section.files", "files")
                                .aria_label("Files")
                                .child(div().text_xs().child(count)),
                        )
                        .on_change(move |next, _, cx| {
                            let section = next.first().map_or(DetailSection::Conversation, |v| {
                                DetailSection::from_key(v.as_ref())
                            });
                            on_switch.update(cx, |this, cx| this.show_section(section, cx));
                        }),
                )
                .into_any_element()
        } else {
            div()
                .pt(px(6.))
                .text_sm()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child("Conversation")
                .into_any_element()
        };
        div()
            .id("hosted.detail")
            .size_full()
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(999.))
                            .bg(color.opacity(0.15))
                            .text_color(color)
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(
                                lucide(item_icon(kind, &item))
                                    .size(px(12.))
                                    .text_color(color),
                            )
                            .child(item_state_label(&item)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child(format!("#{}", item.number)),
                    ),
            )
            .when(!editing, |this| {
                this.child(
                    div()
                        .text_xl()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(item.title.clone()),
                )
            })
            .children(editor)
            .child(div().text_xs().text_color(c.muted_foreground).child(meta))
            .when_some(item.pull.clone(), |this, pull| {
                let head = match &pull.head_fork {
                    Some(fork) => format!("{fork}:{}", pull.head),
                    None => pull.head.clone(),
                };
                let style = theme.clone();
                // Another base for an open pull request, from the remote's
                // branches.
                let base_picker = match (base_menu.clone(), setting_base) {
                    (_, true) => Some(
                        div()
                            .text_color(c.muted_foreground)
                            .child("Saving…")
                            .into_any_element(),
                    ),
                    (Some(menu), false) => Some(
                        Menu::new(&menu, "Change base branch")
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
                                lucide(LucideIcon::ChevronDown)
                                    .size(px(14.))
                                    .text_color(c.muted_foreground),
                            )
                            .into_any_element(),
                    ),
                    (None, false) => None,
                };
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .font_family(theme.fonts.mono.clone())
                        .child(branch_chip(head, cx))
                        .child(
                            lucide(LucideIcon::ArrowRight)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        )
                        .child(branch_chip(pull.base, cx))
                        .children(base_picker),
                )
            })
            .when(!item.labels.is_empty() && !editing, |this| {
                this.child(labels)
            })
            // People, milestone and links as one compact block.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(assignees_row)
                    .children(milestone_row)
                    .children(closes_row)
                    .children(reviewers_row),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .when(item.pull.is_some(), |this| {
                        this.child(
                            Button::new("hosted.check-out")
                                .variant(ButtonVariant::Default)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::GitBranch)
                                        .size(px(14.))
                                        .text_color(c.primary_foreground),
                                )
                                .label("Check Out")
                                .disabled(!can_check_out)
                                .on_click(move |_, _, cx| {
                                    check_out.update(cx, Self::check_out);
                                }),
                        )
                        .child(
                            div()
                                .id("hosted.worktree.tip")
                                .tooltip(|_, cx| {
                                    crate::ui::tooltip::text_tooltip(
                                        "Check it out in a folder of its own, leaving this one as it is"
                                            .into(),
                                        cx,
                                    )
                                })
                                .child(
                                    Button::new("hosted.worktree")
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .child(
                                            lucide(LucideIcon::FolderGit2)
                                                .size(px(14.))
                                                .text_color(c.foreground),
                                        )
                                        .label("Open in Worktree")
                                        .disabled(!can_check_out)
                                        .on_click(move |_, _, cx| {
                                            in_worktree.update(cx, Self::check_out_in_worktree);
                                        }),
                                ),
                        )
                    })
                    .when(item.pull.is_none() && item.state == ItemState::Open, |this| {
                        this.child(
                            div()
                                .id("hosted.start-branch.tip")
                                .tooltip(|_, cx| {
                                    crate::ui::tooltip::text_tooltip(
                                        "A branch for this issue, whose pull request closes it"
                                            .into(),
                                        cx,
                                    )
                                })
                                .child(
                                    Button::new("hosted.start-branch")
                                        .variant(ButtonVariant::Default)
                                        .size(ButtonSize::Sm)
                                        .child(
                                            lucide(LucideIcon::GitBranchPlus)
                                                .size(px(14.))
                                                .text_color(c.primary_foreground),
                                        )
                                        .label("Start Branch")
                                        .on_click(move |_, _, cx| {
                                            start_branch.update(cx, Self::start_branch);
                                        }),
                                ),
                        )
                    })
                    .child(
                        Button::new("hosted.browser")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::ExternalLink)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label("Open in Browser")
                            .on_click(move |_, _, cx| cx.open_url(&web)),
                    )
                    // Managing the item comes after working with it, quieter.
                    .child(div().flex_1())
                    .when_some(leftover, |this, leftover| {
                        let tooltip: SharedString = if leftover.local {
                            format!("Delete {} on {} and here", leftover.branch, leftover.remote)
                        } else {
                            format!("Delete {} on {}", leftover.branch, leftover.remote)
                        }
                        .into();
                        this.child(
                            div()
                                .id("hosted.delete-branch.tip")
                                .tooltip(move |_, cx| {
                                    crate::ui::tooltip::text_tooltip(tooltip.clone(), cx)
                                })
                                .child(
                                    Button::new("hosted.delete-branch")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::Sm)
                                        .child(
                                            lucide(LucideIcon::Trash)
                                                .size(px(14.))
                                                .text_color(c.foreground),
                                        )
                                        .label("Delete Branch")
                                        .on_click(move |_, _, cx| {
                                            delete_branch.update(cx, Self::delete_merged_branch);
                                        }),
                                ),
                        )
                    })
                    .when(!editing, |this| {
                        this.child(
                            Button::new("hosted.edit")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::Pencil)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label("Edit")
                                .on_click(move |_, window, cx| {
                                    edit.update(cx, |this, cx| this.start_edit(window, cx));
                                }),
                        )
                    })
                    .when(can_set_draft && item.state == ItemState::Open, |this| {
                        this.child(
                            Button::new("hosted.to-draft")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::GitPullRequestDraft)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label(if drafting {
                                    "Converting…"
                                } else {
                                    "Convert to Draft"
                                })
                                .disabled(drafting)
                                .on_click(move |_, _, cx| {
                                    to_draft.update(cx, |this, cx| this.set_draft(true, cx));
                                }),
                        )
                    })
                    .when(can_change_state, |this| {
                        this.child(
                            Button::new("hosted.toggle-open")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label(toggle_label)
                                .disabled(changing_state)
                                .on_click(move |_, _, cx| toggle.update(cx, Self::toggle_open)),
                        )
                    })
                    .when(can_close_not_planned, |this| {
                        this.child(
                            Button::new("hosted.close-not-planned")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::CircleSlash)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label("Close as Not Planned")
                                .disabled(changing_state)
                                .on_click(move |_, _, cx| {
                                    not_planned.update(cx, Self::close_not_planned);
                                }),
                        )
                    }),
            )
            .children(checks_box)
            .children(draft_row)
            .children(behind_row)
            .children(blockers_box)
            .children(merge_row)
            .children(merged_here)
            .when_some(action_error, |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(div().h(px(1.)).bg(c.border))
            // The editor holds the description while it is edited.
            .when(!editing, |this| this.child(body))
            .child(section_switch)
            .when(section != DetailSection::Conversation, |this| this.child(files))
            .when(section == DetailSection::Conversation, |this| {
                this.child(conversation).children(reply)
            })
            .into_any_element()
    }

    /// The display name of `username`, when the host gave one for them
    /// anywhere Bonsai has read: the people who can be assigned, authors
    /// and commenters. Azure DevOps names people by email address, which
    /// reads badly beside the names it gives authors.
    fn display_name(&self, username: &str) -> Option<String> {
        let same = |p: &&Person| p.username.eq_ignore_ascii_case(username);
        let candidates = match &self.candidates {
            Some(Candidates::Loaded(people)) => people.as_slice(),
            _ => &[],
        };
        let commenters = self.conversations.values().flat_map(|c| match c {
            Conversation::Loaded(comments) => comments.as_slice(),
            _ => &[],
        });
        candidates
            .iter()
            .chain(self.items.iter().map(|i| &i.author))
            .chain(commenters.map(|c| &c.author))
            .find(same)
            .and_then(|p| p.display_name.clone())
            .filter(|name| !name.is_empty())
    }

    /// A person's chip: their name, with the username or email in its
    /// tooltip when the two differ.
    fn person_tag(&self, id: (&'static str, usize), username: &str) -> AnyElement {
        match self.display_name(username) {
            Some(name) => {
                let tip = SharedString::from(username.to_owned());
                div()
                    .id(id)
                    .child(Tag::new(id, name))
                    .tooltip(move |_, cx| crate::ui::tooltip::text_tooltip(tip.clone(), cx))
                    .into_any_element()
            }
            None => Tag::new(id, username.to_owned()).into_any_element(),
        }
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

    /// One event in an item's conversation, as a line between comments.
    fn render_event(event: &TimelineEvent, cx: &App) -> AnyElement {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let icon = match &event.kind {
            EventKind::Labeled(_) | EventKind::Unlabeled(_) => LucideIcon::Tag,
            EventKind::Assigned(_) => LucideIcon::UserPlus,
            EventKind::Unassigned(_) => LucideIcon::UserMinus,
            EventKind::ReviewRequested(_) => LucideIcon::Eye,
            EventKind::Milestoned(_) | EventKind::Demilestoned(_) => LucideIcon::Milestone,
            EventKind::Renamed { .. } => LucideIcon::Pencil,
            EventKind::Closed => LucideIcon::CircleX,
            EventKind::Reopened => LucideIcon::CircleDot,
            EventKind::Merged => LucideIcon::GitMerge,
            EventKind::ForcePushed => LucideIcon::GitCommitHorizontal,
            EventKind::BranchDeleted => LucideIcon::Trash,
            EventKind::Locked => LucideIcon::Lock,
            EventKind::Unlocked => LucideIcon::LockOpen,
        };
        let actor = if event.actor.is_empty() {
            "Someone".to_owned()
        } else {
            event.actor.clone()
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .text_xs()
            .text_color(c.muted_foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .size(px(22.))
                    .rounded_full()
                    .bg(c.muted)
                    .child(lucide(icon).size(px(12.)).text_color(c.muted_foreground)),
            )
            .child(
                div().flex_1().min_w_0().child(
                    gpui_kit::StyledText::new(format!(
                        "{actor} {} · {}",
                        event.describe(),
                        when(&event.created_at)
                    ))
                    .with_highlights([(
                        0..actor.len(),
                        gpui_kit::HighlightStyle {
                            color: Some(c.foreground.into()),
                            font_weight: Some(gpui_kit::FontWeight::MEDIUM),
                            ..Default::default()
                        },
                    )]),
                ),
            )
            .into_any_element()
    }

    /// One comment in an item's conversation, with Edit and Delete on the
    /// account's own.
    fn render_comment(
        view: &Entity<Self>,
        this: &Self,
        number: u64,
        index: usize,
        comment: &Comment,
        cx: &App,
    ) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let state = CommentState::of(this, number, &comment.id);
        let own = state.idle() && this.can_edit_comment(comment);
        let mut header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(comment.author.name().to_owned()),
            )
            .child(
                div()
                    .flex_1()
                    .text_color(c.muted_foreground)
                    .child(when(&comment.created_at)),
            );
        if own {
            header = header.child(Self::comment_actions(
                view,
                &format!("hosted.comment.{index}"),
                &comment.id,
                cx,
            ));
        }
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(if state.confirming {
                c.destructive
            } else {
                c.border
            })
            .child(header);
        if let Some(editor) = &state.editing {
            card = card.child(Self::comment_editor(view, editor, state.saving, cx));
        } else {
            card = card.child(Self::rich_text(
                view,
                SharedString::from(format!("hosted.comment.{number}.{index}")),
                &comment.body,
                cx,
            ));
        }
        if let Some(reactions) = Self::render_reactions(view, this, index, comment, cx) {
            card = card.child(reactions);
        }
        if state.confirming {
            card = card.child(Self::delete_confirm(view, state.saving));
        }
        card.into_any_element()
    }

    /// Edit and Delete buttons for one of the account's own comments.
    fn comment_actions(view: &Entity<Self>, key: &str, id: &str, cx: &App) -> AnyElement {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let on_edit = view.clone();
        let on_delete = view.clone();
        let edit_id = id.to_owned();
        let delete_id = id.to_owned();
        div()
            .flex()
            .items_center()
            .child(
                Button::new(SharedString::from(format!("{key}.edit")))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label("Edit comment")
                    .child(
                        lucide(LucideIcon::Pencil)
                            .size(px(13.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, window, cx| {
                        on_edit.update(cx, |this, cx| this.edit_comment(&edit_id, window, cx));
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("{key}.delete")))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label("Delete comment")
                    .child(
                        lucide(LucideIcon::Trash)
                            .size(px(13.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, _, cx| {
                        on_delete.update(cx, |this, cx| {
                            this.confirm_delete_comment(Some(&delete_id), cx);
                        });
                    }),
            )
            .into_any_element()
    }

    /// The editor for a comment being edited, with Cancel and Save.
    fn comment_editor(
        view: &Entity<Self>,
        editor: &Entity<TextareaState>,
        saving: bool,
        cx: &App,
    ) -> AnyElement {
        let on_save = view.clone();
        let on_cancel = view.clone();
        let empty = editor.read(cx).value().trim().is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(Textarea::new(editor).aria_label("Edit comment"))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("hosted.comment.cancel")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Cancel")
                            .disabled(saving)
                            .on_click(move |_, _, cx| {
                                on_cancel.update(cx, Self::cancel_comment_edit);
                            }),
                    )
                    .child(
                        Button::new("hosted.comment.save")
                            .size(ButtonSize::Sm)
                            .label(if saving { "Saving…" } else { "Save" })
                            .disabled(saving || empty)
                            .on_click(move |_, _, cx| {
                                on_save.update(cx, Self::save_comment_edit);
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Asks to confirm deleting a comment.
    fn delete_confirm(view: &Entity<Self>, saving: bool) -> AnyElement {
        let on_delete = view.clone();
        let on_keep = view.clone();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .pt(px(4.))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .child("Delete this comment? This can't be undone."),
            )
            .child(
                Button::new("hosted.comment.keep")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Keep")
                    .disabled(saving)
                    .on_click(move |_, _, cx| {
                        on_keep.update(cx, |this, cx| this.confirm_delete_comment(None, cx));
                    }),
            )
            .child(
                Button::new("hosted.comment.delete-confirm")
                    .variant(ButtonVariant::Destructive)
                    .size(ButtonSize::Sm)
                    .label(if saving { "Deleting…" } else { "Delete" })
                    .disabled(saving)
                    .on_click(move |_, _, cx| on_delete.update(cx, Self::delete_comment)),
            )
            .into_any_element()
    }

    /// A comment's reactions, each a button that leaves or takes back that
    /// reaction, and a picker for a new one.
    fn render_reactions(
        view: &Entity<Self>,
        this: &Self,
        index: usize,
        comment: &Comment,
        cx: &App,
    ) -> Option<AnyElement> {
        let can_react = this.can_react(comment);
        if comment.reactions.is_empty() && !can_react {
            return None;
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let busy = this.reacting.as_deref() == Some(comment.id.as_str());
        let mut row = div().flex().flex_wrap().items_center().gap(px(6.));
        for reaction in &comment.reactions {
            let mine = this.reacted(&comment.id, &reaction.content);
            let on_click = view.clone();
            let id = comment.id.clone();
            let content = reaction.content.clone();
            row = row.child(
                Button::new(SharedString::from(format!(
                    "hosted.reaction.{index}.{}",
                    reaction.content
                )))
                .variant(if mine {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Outline
                })
                .size(ButtonSize::Xs)
                .aria_label(format!("{} {}", reaction.content, reaction.count))
                .disabled(!can_react || busy)
                .child(format!(
                    "{} {}",
                    reaction_emoji(&reaction.content),
                    reaction.count
                ))
                .on_click(move |_, _, cx| {
                    on_click.update(cx, |this, cx| this.toggle_reaction(&id, &content, cx));
                }),
            );
        }
        if can_react {
            let on_pick = view.clone();
            let id = comment.id.clone();
            row = row.child(
                Button::new(("hosted.reaction.add", index))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label("Add reaction")
                    .disabled(busy)
                    .child(
                        lucide(LucideIcon::FaceSlightlySmilingPlus)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, _, cx| {
                        on_pick.update(cx, |this, cx| this.pick_reaction(&id, cx));
                    }),
            );
        }
        let picking = can_react && this.picking_reaction.as_deref() == Some(comment.id.as_str());
        let picker = picking.then(|| {
            let mut picker = div()
                .flex()
                .flex_wrap()
                .gap(px(2.))
                .p(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .bg(c.popover);
            for content in REACTIONS {
                let on_click = view.clone();
                let id = comment.id.clone();
                picker = picker.child(
                    Button::new(SharedString::from(format!(
                        "hosted.reaction.pick.{index}.{content}"
                    )))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label(content)
                    .child(reaction_emoji(content))
                    .on_click(move |_, _, cx| {
                        on_click.update(cx, |this, cx| this.toggle_reaction(&id, content, cx));
                    }),
                );
            }
            div().flex().child(picker)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(row)
                .children(picker)
                .into_any_element(),
        )
    }

    /// The issues a pull request's description says it closes, each a
    /// button that shows it in Issues.
    fn render_closes(
        view: &Entity<Self>,
        this: &Self,
        item: &Item,
        cx: &App,
    ) -> Option<AnyElement> {
        item.pull.as_ref()?;
        let full_name = this.target()?.full_name.clone();
        let issues = closing_issues(&item.body, &full_name);
        if issues.is_empty() {
            return None;
        }
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let closes = if item.state == ItemState::Merged {
            "Closed"
        } else {
            "Closes"
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child(closes));
        for number in issues {
            let open = view.clone();
            row = row.child(
                Button::new(("hosted.closes", number))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .child(
                        lucide(LucideIcon::CircleDot)
                            .size(px(12.))
                            .text_color(c.success),
                    )
                    .label(format!("#{number}"))
                    .aria_label(format!("Show issue {number}"))
                    .on_click(move |_, _, cx| {
                        open.update(cx, |_, cx| cx.emit(HostedEvent::ShowIssue(number)));
                    }),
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

/// A comment's text around its ```` ```suggestion ```` block, and the
/// suggested code: `None` when it has none.
fn split_suggestion(body: &str) -> Option<(String, String, String)> {
    let lines: Vec<&str> = body.lines().collect();
    let open = lines
        .iter()
        .position(|l| l.trim_start().starts_with("```suggestion"))?;
    let close = open
        + 1
        + lines[open + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with("```"))?;
    Some((
        lines[..open].join("\n").trim().to_owned(),
        lines[open + 1..close].join("\n"),
        lines[close + 1..].join("\n").trim().to_owned(),
    ))
}

fn state_color(state: ItemState, cx: &App) -> gpui_kit::Hsla {
    let c = &UiTheme::read(cx).colors;
    match state {
        ItemState::Open => c.success,
        ItemState::Draft => c.muted_foreground,
        ItemState::Merged => c.info,
        ItemState::Closed => c.destructive,
    }
    .into()
}

fn branch_chip(name: String, cx: &App) -> impl IntoElement {
    let c = &UiTheme::read(cx).colors;
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(c.muted)
        .text_color(c.foreground)
        .child(name)
}

/// A change a reviewer suggested in a line comment: lines `start` to `end`
/// of `path` become `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestedChange {
    pub path: String,
    pub start: u32,
    pub end: u32,
    pub text: String,
}

/// The change a line comment suggests, from its ```` ```suggestion ````
/// block. GitHub marks the lines with the comment's range; GitLab's
/// ```` ```suggestion:-1+2 ```` reaches lines above and below the
/// comment's.
fn suggested_change(comment: &LineComment) -> Option<SuggestedChange> {
    let line = comment.line?;
    let mut lines = comment.comment.body.lines();
    let fence = lines.find(|l| l.trim_start().starts_with("```suggestion"))?;
    let spec = fence.trim().trim_start_matches("```suggestion");
    // GitLab's offsets count from the comment's last line, whatever lines
    // the comment covers; GitHub's block replaces the comment's lines.
    let (start, below) = match spec.strip_prefix(':') {
        Some(range) => {
            let range = range.trim().strip_prefix('-')?;
            let (above, below) = range.split_once('+')?;
            (
                line.checked_sub(above.parse::<u32>().ok()?)?,
                below.parse::<u32>().ok()?,
            )
        }
        // A range that starts on a removed line has no lines of the new
        // file to replace from: GitHub offers no change to apply there.
        None if spec.trim().is_empty() && comment.old_start_line.is_some() => return None,
        None if spec.trim().is_empty() => (comment.start_line.unwrap_or(line).min(line), 0),
        None => return None,
    };
    let mut text = Vec::new();
    let mut closed = false;
    for l in lines {
        if l.trim_start().starts_with("```") {
            closed = true;
            break;
        }
        text.push(l);
    }
    if !closed {
        return None;
    }
    if start == 0 {
        return None;
    }
    Some(SuggestedChange {
        path: comment.path.clone(),
        start,
        end: line + below,
        text: text.join("\n"),
    })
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

/// One entry in an item's conversation.
pub(crate) enum Entry<'a> {
    Comment(usize, &'a Comment),
    Event(&'a TimelineEvent),
}

/// Comments and events together, oldest first. Comments keep their index
/// for editing; at the same moment a comment comes first.
pub(crate) fn timeline<'a>(comments: &'a [Comment], events: &'a [TimelineEvent]) -> Vec<Entry<'a>> {
    let mut entries: Vec<(&str, Entry<'a>)> = comments
        .iter()
        .enumerate()
        .map(|(i, c)| (c.created_at.as_str(), Entry::Comment(i, c)))
        .chain(
            events
                .iter()
                .map(|e| (e.created_at.as_str(), Entry::Event(e))),
        )
        .collect();
    // Hosts write times in different shapes, so compare moments; unreadable
    // ones go last.
    entries.sort_by_key(|(time, _)| {
        let moment = parse_time(time);
        (moment.is_none(), moment)
    });
    entries.into_iter().map(|(_, entry)| entry).collect()
}

/// How far a pull request's branch is behind its base.
fn behind_note(behind: u32, base: &str) -> String {
    let commits = if behind == 1 { "commit" } else { "commits" };
    format!("This branch is {behind} {commits} behind {base}.")
}

impl Render for HostedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.list.stale {
            self.relist();
        }
        self.load_conversation(cx);
        self.update_reviewers_menu(cx);
        self.update_reviewer_menus(cx);
        self.update_assignees_menu(cx);
        self.update_milestone_menu(cx);
        self.update_base_menu(cx);
        self.ensure_composer(window, cx);
        self.swap_unsent(window, cx);
        let search = self.ensure_search(window, cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let selected = FILTERS
            .iter()
            .position(|(f, _)| *f == self.filter)
            .map(|i| SharedString::from(i.to_string()));
        let mut filter = ToggleGroup::new("hosted.filter")
            .aria_label("Which to show")
            .segmented(true)
            .value(selected);
        for (i, (_, label)) in FILTERS.iter().enumerate() {
            filter = filter.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("hosted.filter.{i}")),
                    i.to_string(),
                )
                .aria_label(*label)
                .child(div().text_xs().child(*label)),
            );
        }
        let view = cx.entity();
        let filter = filter.on_change(move |next, _, cx| {
            if let Some((state, _)) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| FILTERS.get(i))
            {
                view.update(cx, |this, cx| this.set_filter(*state, cx));
            }
        });
        let mut involves_options = vec![(Involves::Everyone, "Everyone".to_owned())];
        involves_options.push((
            Involves::Mine,
            match self.kind {
                HostedKind::PullRequests => "Mine".to_owned(),
                HostedKind::Issues => "Opened by Me".to_owned(),
            },
        ));
        // Without reviewers in the list there is nothing to filter by.
        let lists_reviewers = !self
            .session()
            .is_ok_and(|(_, _, provider)| !provider.lists_reviewers());
        if self.kind == HostedKind::PullRequests {
            if lists_reviewers {
                let waiting = self.list.to_review;
                involves_options.push((
                    Involves::ReviewRequested,
                    if waiting > 0 {
                        format!("To Review · {waiting}")
                    } else {
                        "To Review".to_owned()
                    },
                ));
            }
        } else {
            let assigned = self.list.assigned;
            involves_options.push((
                Involves::Assigned,
                if assigned > 0 {
                    format!("Assigned to Me · {assigned}")
                } else {
                    "Assigned to Me".to_owned()
                },
            ));
        }
        let selected = involves_options
            .iter()
            .position(|(i, _)| *i == self.involves)
            .map(|i| SharedString::from(i.to_string()));
        let mut involves = ToggleGroup::new("hosted.involves")
            .aria_label("Whose to show")
            .segmented(true)
            .value(selected);
        for (i, (_, label)) in involves_options.iter().enumerate() {
            involves = involves.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("hosted.involves.{i}")),
                    i.to_string(),
                )
                .aria_label(label.clone())
                .child(div().text_xs().child(label.clone())),
            );
        }
        let values: Vec<Involves> = involves_options.iter().map(|(i, _)| *i).collect();
        let view = cx.entity();
        let involves = involves.on_change(move |next, _, cx| {
            if let Some(involves) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| values.get(i).copied())
            {
                view.update(cx, |this, cx| this.set_involves(involves, cx));
            }
        });
        let ready = matches!(self.availability, Availability::Ready(_));
        let can_fork = self.kind == HostedKind::PullRequests && self.can_fork(cx);
        let forking = self.fork == ForkState::Forking;
        let fork_notice = self
            .fork_notice()
            .map(|(ok, text)| (ok, text.clone()))
            .filter(|_| self.kind == HostedKind::PullRequests);
        let title = match self.kind {
            HostedKind::PullRequests => "Pull requests",
            HostedKind::Issues => "Issues",
        };
        let open = self.list.open;
        let header = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .when(ready && open > 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(format!("· {open} open")),
                                )
                            }),
                    )
                    .when(self.loading, |this| {
                        this.child(Spinner::new("hosted.loading"))
                    })
                    .when(can_fork, |this| {
                        this.child(
                            Button::new("hosted.fork")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::GitFork)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label(if forking { "Forking…" } else { "Fork" })
                                .disabled(forking)
                                .on_click(cx.listener(|this, _, _, cx| this.fork(cx))),
                        )
                    })
                    .when(
                        ready && (self.kind == HostedKind::PullRequests || self.has_issues()),
                        |this| {
                            let kind = self.kind;
                            this.child(
                                Button::new("hosted.create")
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Sm)
                                    .child(
                                        lucide(match kind {
                                            HostedKind::PullRequests => {
                                                LucideIcon::GitPullRequestCreate
                                            }
                                            HostedKind::Issues => LucideIcon::CirclePlus,
                                        })
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                    )
                                    .label(match kind {
                                        HostedKind::PullRequests => "New Pull Request",
                                        HostedKind::Issues => "New Issue",
                                    })
                                    .aria_label(match kind {
                                        HostedKind::PullRequests => "New Pull Request",
                                        HostedKind::Issues => "New Issue",
                                    })
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(match kind {
                                            HostedKind::PullRequests => {
                                                HostedEvent::CreatePullRequest
                                            }
                                            HostedKind::Issues => HostedEvent::CreateIssue,
                                        });
                                    })),
                            )
                        },
                    )
                    .child(
                        Button::new("hosted.reload")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .child(
                                lucide(LucideIcon::RefreshCw)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .aria_label("Reload")
                            .disabled(!ready || self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .when_some(fork_notice, |this, (ok, text)| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(if ok {
                            c.muted_foreground
                        } else {
                            c.destructive
                        })
                        .child(text),
                )
            })
            // Which and whose on one line, so the list starts higher.
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(filter)
                    .child(involves),
            )
            .child(Input::new(&search).aria_label("Filter"))
            .children(self.render_search_note(cx));
        let status = self.render_status(cx);
        let mut list = div()
            .id("hosted.list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for &i in &self.list.shown {
            list = list.child(self.render_row(&self.items[i], cx));
        }
        if self.list.shown.is_empty() && !self.items.is_empty() {
            list = list.child(
                div()
                    .p(px(16.))
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(match (self.involves, self.kind) {
                        _ if !self.query.is_empty() => "Nothing loaded matches the filter.",
                        (Involves::ReviewRequested, _) => "No one is waiting on your review here.",
                        (Involves::Assigned, _) => "None of these are assigned to you.",
                        (_, HostedKind::PullRequests) => "None of these are yours.",
                        (_, HostedKind::Issues) => "You didn't open any of these.",
                    }),
            );
        }
        if self.can_load_more() {
            list = list.child(
                div().p(px(12.)).child(
                    Button::new("hosted.more")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Load More")
                        .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                ),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .when(ready, |this| this.child(header))
            .child(match status {
                Some(status) if self.items.is_empty() || self.error.is_some() => status,
                _ => list.into_any_element(),
            })
    }
}

/// Whether `item` matches every word of `query`, ignoring case: `#12`
/// matches a number starting 12, `author:ada`, `label:bug` and
/// `milestone:1.0` match those fields, and any other word matches the title,
/// number, author, labels, milestone or branches.
#[must_use]
pub fn matches_query(item: &Item, query: &str) -> bool {
    let has = |text: &str, word: &str| text.to_lowercase().contains(word);
    query.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        if let Some(number) = word.strip_prefix('#') {
            return item.number.to_string().starts_with(number);
        }
        if let Some(author) = word.strip_prefix("author:") {
            return has(&item.author.username, author) || has(item.author.name(), author);
        }
        if let Some(label) = word
            .strip_prefix("label:")
            .or_else(|| word.strip_prefix("tag:"))
        {
            return item.labels.iter().any(|l| has(&l.name, label));
        }
        if let Some(milestone) = word.strip_prefix("milestone:") {
            return item
                .milestone
                .as_ref()
                .is_some_and(|m| has(&m.title, milestone));
        }
        has(&item.title, &word)
            || item.number.to_string() == word
            || has(&item.author.username, &word)
            || has(item.author.name(), &word)
            || item.labels.iter().any(|l| has(&l.name, &word))
            || item.kinds.iter().any(|k| has(k, &word))
            || item
                .milestone
                .as_ref()
                .is_some_and(|m| has(&m.title, &word))
            || item
                .pull
                .as_ref()
                .is_some_and(|pull| has(&pull.head, &word) || has(&pull.base, &word))
    })
}

/// The search field's placeholder: the filters [`matches_query`] knows, in
/// the host's words. Azure DevOps has tags, not labels or milestones.
fn search_hint(kind: HostedKind, provider: Option<ProviderKind>) -> &'static str {
    let azure = provider == Some(ProviderKind::AzureDevOps);
    match (kind, azure) {
        (HostedKind::PullRequests, false) => {
            "Filter by title, #number, author:, label:, milestone: or branch"
        }
        (HostedKind::Issues, false) => "Filter by title, #number, author:, label: or milestone:",
        (HostedKind::PullRequests, true) => "Filter by title, #number, author:, tag: or branch",
        (HostedKind::Issues, true) => "Filter by title, #number, author: or tag:",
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
    fn links_references_outside_code() {
        let home = "https://github.com/ada/engine";
        assert_eq!(
            link_references("Fixes #12, see (#3).", home, false),
            "Fixes [#12](https://github.com/ada/engine/issues/12), see \
             ([#3](https://github.com/ada/engine/issues/3))."
        );
        assert_eq!(
            link_references("`#12` and\n```\n#13\n```\n#14", home, false),
            "`#12` and\n```\n#13\n```\n[#14](https://github.com/ada/engine/issues/14)"
        );
        assert_eq!(
            link_references("a#1 #2b [#3](x) # 4 #", home, false),
            "a#1 #2b [#3](x) # 4 #"
        );
        let lab = "https://gitlab.com/ada/engine";
        assert_eq!(
            link_references("Needs !7 and #2!", lab, true),
            "Needs [!7](https://gitlab.com/ada/engine/-/merge_requests/7) and \
             [#2](https://gitlab.com/ada/engine/-/issues/2)!"
        );
        assert_eq!(link_references("Needs !7", home, false), "Needs !7");
    }

    #[test]
    fn reads_references_from_links() {
        let home = "https://github.com/ada/engine";
        assert_eq!(
            reference_in(&format!("{home}/issues/12"), home),
            Some((12, false))
        );
        assert_eq!(
            reference_in(&format!("{home}/pull/7#discussion"), home),
            Some((7, true))
        );
        assert_eq!(
            reference_in(
                "https://gitlab.com/ada/engine/-/merge_requests/3",
                "https://gitlab.com/ada/engine"
            ),
            Some((3, true))
        );
        assert_eq!(
            reference_in("https://github.com/ada/other/issues/1", home),
            None
        );
        assert_eq!(reference_in(&format!("{home}/blob/main/a.rs"), home), None);
        let project = "https://dev.azure.com/fabrikam/Fiber%20Cloud";
        let linked = link_work_items("Fixes #12 and `#13`", project);
        assert_eq!(
            linked,
            format!("Fixes [#12]({project}/_workitems/edit/12) and `#13`")
        );
        assert_eq!(
            reference_in(&format!("{project}/_workitems/edit/12"), project),
            Some((12, false))
        );
    }

    #[test]
    fn finds_the_issues_a_description_closes() {
        let body = "Adds the bar.\n\nFixes #12, closes ada/engine#15 and resolves \
                    https://github.com/ada/engine/issues/7.\n\
                    Fixes: #12\nCloses grace/other#3\nSee #40, fixed-width #41\n\
                    Resolves https://gitlab.com/ada/engine/-/issues/9";
        assert_eq!(closing_issues(body, "ada/engine"), vec![12, 15, 7, 9]);
        assert_eq!(closing_issues("**Closes #5**", "ada/engine"), vec![5]);
        assert_eq!(
            closing_issues("Closes nothing", "ada/engine"),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn filters_items_by_words_and_fields() {
        let item = Item {
            number: 142,
            title: "Add the Sync bar".into(),
            body: String::new(),
            author: Person {
                username: "grace".into(),
                display_name: Some("Grace Hopper".into()),
                avatar_url: None,
            },
            state: ItemState::Open,
            labels: vec![Label {
                name: "ui".into(),
                color: None,
            }],
            assignees: Vec::new(),
            milestone: Some(Milestone {
                id: 3,
                title: "Spring 1.4".into(),
                due_on: None,
            }),
            comments: None,
            created_at: String::new(),
            updated_at: String::new(),
            web_url: String::new(),
            pull: Some(PullInfo {
                head: "feature/sync".into(),
                head_fork: None,
                head_sha: None,
                base: "main".into(),
                auto_merge: false,
                reviewers: Vec::new(),
            }),
            not_planned: false,
            kinds: Vec::new(),
        };
        for query in [
            "",
            "sync",
            "SYNC bar",
            "#14",
            "142",
            "author:grace",
            "author:hopper",
            "label:UI",
            "tag:ui",
            "milestone:spring",
            "1.4",
            "feature/",
            "hopper sync",
        ] {
            assert!(matches_query(&item, query), "{query:?} matches");
        }
        for query in [
            "#2",
            "14",
            "author:ada",
            "label:bug",
            "milestone:summer",
            "sync crash",
        ] {
            assert!(!matches_query(&item, query), "{query:?} doesn't match");
        }
    }

    #[test]
    fn keeps_a_no_newline_note_whole() {
        assert_eq!(line_text("+new"), "new");
        assert_eq!(line_text(" keep"), "keep");
        assert_eq!(line_text("-"), "");
        assert_eq!(line_text(""), "");
        assert_eq!(
            line_text("\\ No newline at end of file"),
            "\\ No newline at end of file"
        );
    }

    #[test]
    fn numbers_diff_lines() {
        let patch = "@@ -10,3 +10,4 @@ fn x\n keep\n-old\n+new\n+more\n keep2\n\\ No newline at end of file";
        assert_eq!(
            line_numbers(patch),
            [
                (None, None),
                (Some(10), Some(10)),
                (Some(11), None),
                (None, Some(11)),
                (None, Some(12)),
                (Some(12), Some(13)),
                (None, None),
            ]
        );
    }

    #[test]
    fn reads_rfc3339_times() {
        let at = |s| {
            parse_time(s)
                .unwrap()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };
        assert_eq!(at("1970-01-01T00:00:00Z"), 0);
        assert_eq!(at("2026-11-12T09:00:00Z"), 1_794_474_000);
        assert_eq!(at("2026-11-02T09:00:00.000000+00:00"), 1_793_610_000);
        assert_eq!(at("2026-11-12T10:30:00+01:30"), 1_794_474_000);
        assert_eq!(parse_time("yesterday"), None);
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

    fn line_comment(body: &str, line: u32, start_line: Option<u32>) -> LineComment {
        LineComment {
            path: "src/lib.rs".into(),
            line: Some(line),
            old_line: None,
            start_line,
            old_start_line: None,
            comment: Comment {
                id: String::new(),
                author: Person::default(),
                body: body.into(),
                created_at: String::new(),
                reactions: Vec::new(),
            },
            thread: "1".into(),
            resolved: false,
        }
    }

    #[test]
    fn counts_reactions_in_order() {
        let mut reactions = Vec::new();
        count_reaction(&mut reactions, "rocket", true);
        count_reaction(&mut reactions, "+1", true);
        count_reaction(&mut reactions, "+1", true);
        count_reaction(&mut reactions, "heart", true);
        let shown = |r: &[Reaction]| {
            r.iter()
                .map(|r| format!("{}{}", r.content, r.count))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&reactions), ["+12", "heart1", "rocket1"]);
        count_reaction(&mut reactions, "+1", false);
        count_reaction(&mut reactions, "heart", false);
        count_reaction(&mut reactions, "eyes", false);
        assert_eq!(shown(&reactions), ["+11", "rocket1"]);
    }

    #[test]
    fn reads_due_dates() {
        assert_eq!(due_text("2026-12-10"), "Due Dec 10, 2026");
        assert_eq!(due_text("2027-01-05"), "Due Jan 5, 2027");
        assert_eq!(due_text("soon"), "Due soon");
    }

    #[test]
    fn reads_suggested_changes() {
        let github = line_comment(
            "Shorter:\n```suggestion\nlet a = 1;\nlet b = 2;\n```\nThanks",
            12,
            Some(10),
        );
        assert_eq!(
            suggested_change(&github),
            Some(SuggestedChange {
                path: "src/lib.rs".into(),
                start: 10,
                end: 12,
                text: "let a = 1;\nlet b = 2;".into(),
            })
        );
        let gitlab = line_comment("```suggestion:-1+2\nx\n```", 5, None);
        let change = suggested_change(&gitlab).unwrap();
        assert_eq!((change.start, change.end), (4, 7));
        // Deleting the line.
        let delete = line_comment("```suggestion\n```", 3, None);
        assert_eq!(suggested_change(&delete).unwrap().text, "");
        for body in [
            "No code here",
            "```suggestion\nnever closed",
            "```rust\nx\n```",
        ] {
            assert_eq!(suggested_change(&line_comment(body, 3, None)), None);
        }
    }

    /// `ReviewProgress::mark` as it was first written: saved marks must keep
    /// matching.
    #[test]
    fn reads_a_suggestion_on_a_range_of_lines() {
        // GitHub: the block replaces the comment's lines.
        let github = line_comment("```suggestion\na\nb\n```", 12, Some(10));
        let change = suggested_change(&github).unwrap();
        assert_eq!((change.start, change.end), (10, 12));
        // GitLab: the offsets count from the last line, whatever the range.
        let gitlab = line_comment("```suggestion:-2+0\na\n```", 12, Some(10));
        let change = suggested_change(&gitlab).unwrap();
        assert_eq!((change.start, change.end), (10, 12));
        // A range from a removed line has no first new line to replace from.
        let mut across = line_comment("```suggestion\na\n```", 12, None);
        across.old_start_line = Some(11);
        assert_eq!(suggested_change(&across), None);
    }

    fn range_file() -> ChangedFile {
        // Rows: 0 @@, 1 keep (10/10), 2 -gone (11/-), 3 +first (-/11),
        // 4 +second (-/12), 5 keep (12/13), 6 @@, 7 +late (-/40).
        changed_file(
            "src/sync.rs",
            Some(
                "@@ -10,3 +10,4 @@\n keep\n-gone\n+first\n+second\n keep\n@@ -30,0 +40,1 @@\n+late"
                    .into(),
            ),
        )
    }

    #[test]
    fn picks_a_range_of_diff_lines_in_one_hunk() {
        let file = range_file();
        let ((first, last), target) = range_target(&file, 4, 2).unwrap();
        assert_eq!((first, last), (2, 4));
        assert_eq!((target.old_line, target.new_line), (None, Some(12)));
        let start = target.start.unwrap();
        assert_eq!((start.old_line, start.new_line), (Some(11), None));
        // GitLab's positions: the removed line sits before new 11, the
        // added one after old 11.
        assert_eq!(start.start_position, (11, 11));
        assert_eq!(start.end_position, (12, 12));
        assert_eq!(target_lines_text(&target), "old line 11 to line 12");

        // A drag past the hunk stops at its edge, and the header is left off.
        let ((first, last), target) = range_target(&file, 3, 7).unwrap();
        assert_eq!((first, last), (3, 5));
        assert_eq!(target_lines_text(&target), "lines 11–13");
        let ((first, _), _) = range_target(&file, 3, 0).unwrap();
        assert_eq!(first, 1);

        // One row is a comment on one line.
        let (_, target) = range_target(&file, 7, 7).unwrap();
        assert_eq!(target.start, None);
        assert_eq!(target.new_line, Some(40));
        assert!(range_target(&file, 0, 0).is_none(), "a header is no line");
    }

    #[test]
    fn names_the_lines_a_comment_covers() {
        assert_eq!(lines_text(None, (None, Some(7))), "line 7");
        assert_eq!(lines_text(None, (Some(4), None)), "old line 4");
        assert_eq!(lines_text(None, (None, None)), "outdated");
        assert_eq!(
            lines_text(Some((None, Some(12))), (None, Some(18))),
            "lines 12–18"
        );
        assert_eq!(
            lines_text(Some((Some(3), None)), (Some(5), None)),
            "old lines 3–5"
        );
        assert_eq!(
            lines_text(Some((None, Some(7))), (None, Some(7))),
            "line 7",
            "a range of one line"
        );
        let mut comment = line_comment("Hm", 18, Some(12));
        assert_eq!(capitalize(&comment_lines_text(&comment)), "Lines 12–18");
        comment.start_line = None;
        comment.old_start_line = Some(11);
        assert_eq!(comment_lines_text(&comment), "old line 11 to line 18");
    }

    fn first_mark(file: &ChangedFile) -> String {
        let text = file.patch.as_deref().map_or_else(
            || format!("{}+{}-{}", file.path, file.additions, file.deletions),
            str::to_owned,
        );
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{}\u{0}{hash:016x}", file.path)
    }

    fn changed_file(name: &str, patch: Option<String>) -> ChangedFile {
        ChangedFile {
            path: name.into(),
            old_path: None,
            change: FileChange::Modified,
            additions: 3,
            deletions: 1,
            patch,
        }
    }

    #[test]
    fn works_out_a_files_facts_once() {
        let long: String = std::iter::once("@@ -1,600 +1,601 @@\n".to_owned())
            .chain((0..600).map(|n| format!("+line {n}\n")))
            .collect();
        for file in [
            changed_file("src/sync.rs", Some("@@ -1 +1 @@\n-a\n+b\n".into())),
            changed_file("big.rs", Some(long)),
            changed_file("empty.rs", Some(String::new())),
            changed_file("image.png", None),
        ] {
            let facts = FileFacts::new(&file);
            assert_eq!(facts.mark, first_mark(&file), "{}", file.path);
            assert_eq!(facts.mark, ReviewProgress::mark(&file));
            let patch = file.patch.as_deref().unwrap_or_default();
            assert_eq!(facts.lines, patch.lines().count());
            let mut numbers = line_numbers(patch);
            numbers.truncate(PATCH_LINES);
            assert_eq!(facts.numbers, numbers);
        }
        assert_eq!(
            ReviewProgress::mark(&changed_file("a.rs", Some(String::new()))),
            "a.rs\u{0}cbf29ce484222325"
        );
    }

    fn list_item(number: u64, author: &str, state: ItemState) -> Item {
        Item {
            number,
            title: format!("Item {number}"),
            body: String::new(),
            author: Person {
                username: author.into(),
                display_name: None,
                avatar_url: None,
            },
            state,
            labels: Vec::new(),
            assignees: Vec::new(),
            milestone: None,
            comments: None,
            created_at: String::new(),
            updated_at: String::new(),
            web_url: String::new(),
            pull: None,
            not_planned: false,
            kinds: Vec::new(),
        }
    }

    #[test]
    fn works_out_the_list_when_items_query_or_filter_change() {
        let mut items = vec![
            list_item(3, "ada", ItemState::Open),
            list_item(2, "grace", ItemState::Draft),
            list_item(1, "linus", ItemState::Closed),
        ];
        let list = ListCache::new(&items, Some("ada"), Involves::Everyone, |item| {
            matches_query(item, "")
        });
        assert_eq!(list.shown, [0, 1, 2]);
        assert_eq!((list.open, list.assigned, list.to_review), (2, 0, 0));
        assert_eq!(list.positions[&1], 2);

        let list = ListCache::new(&items, Some("ada"), Involves::Everyone, |item| {
            matches_query(item, "#2")
        });
        assert_eq!(list.shown, [1]);
        let list = ListCache::new(&items, Some("ada"), Involves::Mine, |item| {
            matches_query(item, "")
        });
        assert_eq!(list.shown, [0]);
        let list = ListCache::new(&items, None, Involves::Mine, |item| matches_query(item, ""));
        assert_eq!(list.shown, [] as [usize; 0]);

        items[1].assignees.push("Ada".into());
        items[2].state = ItemState::Open;
        items.push(list_item(9, "ada", ItemState::Merged));
        let list = ListCache::new(&items, Some("ada"), Involves::Assigned, |item| {
            matches_query(item, "")
        });
        assert_eq!(list.shown, [1]);
        assert_eq!((list.open, list.assigned), (3, 1));
        assert_eq!(list.positions[&9], 3);
        let list = ListCache::new(&items, Some("ada"), Involves::Mine, |item| {
            matches_query(item, "item")
        });
        assert_eq!(list.shown, [0, 3]);
    }
}
