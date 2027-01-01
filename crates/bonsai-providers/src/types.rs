//! What every provider shares (CONTEXT.md: Provider, Account, Remote
//! repository).

use serde::{Deserialize, Serialize};

use crate::{BoxFuture, RunInputs};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderKind {
    GitHub,
    GitLab,
    Bitbucket,
    /// Gitea or Forgejo, such as Codeberg.
    Gitea,
    /// Azure DevOps Services (`dev.azure.com`) or Azure DevOps Server.
    AzureDevOps,
}

impl ProviderKind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::Gitea => "Gitea",
            Self::AzureDevOps => "Azure DevOps",
        }
    }
}

/// One signed-in identity on one provider host. The token is kept in the
/// Keychain under (`host`, `username`), not here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub kind: ProviderKind,
    /// The web host, such as `github.com` or `gitlab.example.com`.
    pub host: String,
    /// The API base URL, such as `https://api.github.com`.
    pub api_url: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// A repository a provider account can see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRepository {
    /// `owner/name`, or the full namespace path on GitLab.
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub description: Option<String>,
    pub private: bool,
    pub fork: bool,
    pub archived: bool,
    pub default_branch: Option<String>,
    pub clone_https: String,
    pub clone_ssh: Option<String>,
    pub web_url: String,
    /// When it last changed, as the provider reports it (RFC 3339).
    pub updated_at: Option<String>,
    /// How many accounts starred it, where the host says.
    #[serde(default)]
    pub stars: Option<u64>,
    /// The main language, as the host detects it.
    #[serde(default)]
    pub language: Option<String>,
}

/// One page of results and where the next one starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass back in [`RepositoryQuery::cursor`] for the next page.
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepositoryQuery {
    /// Text to search names and descriptions for; empty lists everything.
    pub search: String,
    /// The page to fetch, from [`Page::next`].
    pub cursor: Option<String>,
}

/// Where the remote browser looks for repositories (CONTEXT.md: Remote
/// repository).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum RepositoryScope {
    /// The account's own, its collaborations and its organizations'.
    #[default]
    Mine,
    /// Repositories the account has starred.
    Starred,
    /// Every repository on the host the account can see that matches the
    /// search; nothing without a search.
    Everywhere,
    /// One organization's repositories (a group's on GitLab, subgroups
    /// included), by its path.
    Organization(String),
}

/// A repository to create, for publishing a local one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRepository {
    pub name: String,
    pub description: Option<String>,
    pub private: bool,
    /// An organization or group to create it in; `None` is the account.
    pub owner: Option<String>,
}

/// Where a pull request or issue stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemState {
    Open,
    /// An open pull request marked as not ready for review.
    Draft,
    Merged,
    Closed,
}

impl ItemState {
    #[must_use]
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::Draft)
    }
}

/// Which pull requests or issues to list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StateFilter {
    #[default]
    Open,
    /// Closed and merged.
    Closed,
    All,
}

impl StateFilter {
    #[must_use]
    pub fn keeps(self, state: ItemState) -> bool {
        match self {
            Self::Open => state.is_open(),
            Self::Closed => !state.is_open(),
            Self::All => true,
        }
    }
}

/// A person on the provider: an author or a reporter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

impl Person {
    #[must_use]
    pub fn name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.username)
    }
}

/// Someone asked to review a pull request: a person, or a team whose
/// members any one of can review for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reviewer {
    /// A person, by username.
    Person(String),
    /// A team, by what the host's API names it by when asking for it
    /// (GitHub's slug, Gitea's name, an Azure DevOps group's unique
    /// name), and the name it shows.
    Team { slug: String, name: String },
}

impl Reviewer {
    /// A team the host names the same way it shows it.
    #[must_use]
    pub fn team(name: impl Into<String>) -> Self {
        let name = name.into();
        Self::Team {
            slug: name.clone(),
            name,
        }
    }

    /// What the host's API names it by: a username or a team's slug.
    #[must_use]
    pub fn key(&self) -> &str {
        match self {
            Self::Person(username) => username,
            Self::Team { slug, .. } => slug,
        }
    }

    /// What it shows as.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Person(username) => username,
            Self::Team { name, .. } => name,
        }
    }

    #[must_use]
    pub fn is_team(&self) -> bool {
        matches!(self, Self::Team { .. })
    }

    /// Whether this is the person `username`.
    #[must_use]
    pub fn is_person(&self, username: &str) -> bool {
        matches!(self, Self::Person(name) if name.eq_ignore_ascii_case(username))
    }

    /// Whether both name the same person or the same team, whatever the
    /// case.
    #[must_use]
    pub fn same_as(&self, other: &Self) -> bool {
        self.is_team() == other.is_team() && self.key().eq_ignore_ascii_case(other.key())
    }
}

/// A person, by username.
impl From<&str> for Reviewer {
    fn from(username: &str) -> Self {
        Self::Person(username.to_owned())
    }
}

/// A person, by username.
impl From<String> for Reviewer {
    fn from(username: String) -> Self {
        Self::Person(username)
    }
}

/// Where one reviewer's review of a pull request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReviewState {
    /// Asked, and not reviewed since.
    Requested,
    Approved,
    ChangesRequested,
    /// Reviewed with comments only, or (GitLab) reviewed without a
    /// verdict.
    Commented,
    /// Their review was dismissed.
    Dismissed,
    /// They declined to review it (Azure DevOps).
    Declined,
}

impl ReviewState {
    /// The state in words, for the reviewers row.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Requested => "Pending",
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::Commented => "Commented",
            Self::Dismissed => "Dismissed",
            Self::Declined => "Declined",
        }
    }

    /// Whether they have reviewed it already, so a review can be asked
    /// for again.
    #[must_use]
    pub fn has_reviewed(self) -> bool {
        matches!(
            self,
            Self::Approved | Self::ChangesRequested | Self::Commented | Self::Dismissed
        )
    }

    /// Whether the review counts for or against merging, so it can be
    /// dismissed: GitHub and Gitea dismiss only approvals and change
    /// requests.
    #[must_use]
    pub fn is_verdict(self) -> bool {
        matches!(self, Self::Approved | Self::ChangesRequested)
    }
}

/// One reviewer of a pull request and where their review stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerStatus {
    pub reviewer: Reviewer,
    /// Their full name, when the host gives one apart from the username.
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub state: ReviewState,
    /// The host's id for the review that set `state`, which dismissing it
    /// takes, where reviews have ids.
    pub review_id: Option<String>,
}

impl ReviewerStatus {
    /// A reviewer asked and not reviewed yet.
    #[must_use]
    pub fn requested(reviewer: Reviewer) -> Self {
        Self {
            reviewer,
            display_name: None,
            avatar_url: None,
            state: ReviewState::Requested,
            review_id: None,
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.display_name
            .as_deref()
            .unwrap_or_else(|| self.reviewer.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    /// Six hex digits, without `#`, when the provider has colors.
    pub color: Option<String>,
}

/// A change to a pull request's or issue's title, description or labels.
/// A field left `None` stays as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemEdit {
    pub title: Option<String>,
    /// The new description, in Markdown.
    pub body: Option<String>,
    /// The whole new set of label names.
    pub labels: Option<Vec<String>>,
    /// The branch a pull request merges into, for retargeting it.
    pub base: Option<String>,
}

/// A pull request (a merge request on GitLab).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    /// Markdown, possibly empty.
    pub body: String,
    pub author: Person,
    pub state: ItemState,
    /// The branch with the changes. Empty when a host search left the
    /// branches out: [`Provider::pull_request`] reads them.
    pub head: String,
    /// The repository the head branch is in, when it is a fork.
    pub head_fork: Option<String>,
    /// The head commit, when the provider reports it.
    pub head_sha: Option<String>,
    /// The branch it merges into.
    pub base: String,
    /// Whether the host will merge it once its checks pass.
    pub auto_merge: bool,
    pub labels: Vec<Label>,
    /// People and teams asked to review it who haven't yet, when the list
    /// reports them.
    pub reviewers: Vec<Reviewer>,
    /// Usernames it is assigned to.
    pub assignees: Vec<String>,
    /// The milestone it is in.
    pub milestone: Option<Milestone>,
    /// Comments, when the list reports them.
    pub comments: Option<u32>,
    /// RFC 3339.
    pub created_at: String,
    pub updated_at: String,
    pub web_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author: Person,
    /// `Open` or `Closed`.
    pub state: ItemState,
    pub labels: Vec<Label>,
    /// Usernames it is assigned to.
    pub assignees: Vec<String>,
    /// The milestone it is in.
    pub milestone: Option<Milestone>,
    pub comments: Option<u32>,
    pub created_at: String,
    pub updated_at: String,
    pub web_url: String,
    /// Closed as not planned rather than done (GitHub).
    pub not_planned: bool,
    /// What the host says it is and where it stands, when those aren't
    /// labels: an Azure DevOps work item's type and state, such as
    /// "Issue" and "Doing".
    pub kinds: Vec<String>,
}

/// A milestone pull requests and issues can be grouped under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Milestone {
    /// What the API names it by when setting it: its number on GitHub, its
    /// id on GitLab and Gitea.
    pub id: u64,
    pub title: String,
    /// `YYYY-MM-DD`, when it has a due date.
    pub due_on: Option<String>,
}

/// Orders milestones soonest due first, then those with no due date, by
/// title.
pub(crate) fn sort_milestones(milestones: &mut [Milestone]) {
    milestones.sort_by(|a, b| {
        (a.due_on.is_none(), &a.due_on, &a.title).cmp(&(b.due_on.is_none(), &b.due_on, &b.title))
    });
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemQuery {
    pub state: StateFilter,
    /// The page to fetch, from [`Page::next`].
    pub cursor: Option<String>,
    /// Search the host for these, rather than list everything, where
    /// [`Provider::searches_items`] says it can; ignored where it can't.
    pub search: Option<crate::ItemSearch>,
}

/// Whether a number names a pull request or an issue; their comments live
/// in different places on GitLab and Bitbucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemKind {
    PullRequest,
    Issue,
}

/// What an inbox notification is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationSubject {
    PullRequest,
    Issue,
    Release,
    Commit,
    Other,
}

/// One unread notification or to-do in the account's inbox, for a
/// repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// What the host calls it by, to mark it read.
    pub id: String,
    pub title: String,
    pub subject: NotificationSubject,
    /// The pull request's or issue's number, when it is one.
    pub number: Option<u64>,
    /// Why it reached the account, in words: "Review requested",
    /// "Mentioned".
    pub reason: String,
    /// Where it opens in a browser, when the host says.
    pub web_url: Option<String>,
    /// RFC 3339.
    pub updated_at: String,
    /// The repository it's about, by its full name (`owner/name`, or the
    /// whole namespace path on GitLab), when the host says.
    pub repository: Option<String>,
    /// The repository's page, such as `https://github.com/owner/name`, to
    /// match it with a local clone by `host/path`.
    pub repository_url: Option<String>,
}

impl Notification {
    /// Whether it asks for the account's attention in person: a review
    /// request, a mention or an assignment, worth a system notification.
    #[must_use]
    pub fn wants_attention(&self) -> bool {
        matches!(
            self.reason.as_str(),
            "Review requested" | "Mentioned" | "Team mentioned" | "Assigned"
        )
    }
}

/// One read of the account's whole inbox, with what the host says about
/// reading it again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationPoll {
    /// The unread notifications in every repository, newest first; `None`
    /// when the host said nothing changed since `last_modified`.
    pub notifications: Option<Vec<Notification>>,
    /// What to send back as `If-Modified-Since` on the next read (GitHub's
    /// `Last-Modified`), so an unchanged inbox costs no rate limit.
    pub last_modified: Option<String>,
    /// The fewest seconds the host asks between reads (GitHub's
    /// `X-Poll-Interval`).
    pub poll_interval: Option<u64>,
}

/// Puts a host's reason for a notification into words.
#[must_use]
pub(crate) fn reason_text(reason: &str) -> String {
    match reason {
        "assign" | "assigned" => "Assigned".to_owned(),
        "author" => "You opened it".to_owned(),
        "comment" | "commented" => "New comment".to_owned(),
        "ci_activity" | "build_failed" => "CI finished".to_owned(),
        "invitation" | "member_access_requested" => "Invitation".to_owned(),
        "manual" => "Subscribed".to_owned(),
        "mention" | "mentioned" | "directly_addressed" => "Mentioned".to_owned(),
        "review_requested" | "review_submitted" => "Review requested".to_owned(),
        "security_alert" => "Security alert".to_owned(),
        "state_change" | "marked" => "State changed".to_owned(),
        "subscribed" => "Watching".to_owned(),
        "team_mention" => "Team mentioned".to_owned(),
        "approval_required" | "unmergeable" | "merge_train_removed" => "Needs attention".to_owned(),
        other => {
            let words = other.replace('_', " ");
            let mut chars = words.chars();
            chars
                .next()
                .map_or_default(|first| first.to_uppercase().chain(chars).collect())
        }
    }
}

/// A CI workflow or pipeline that can be started by hand on a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workflow {
    /// What the host calls it by to start it.
    pub id: String,
    pub name: String,
    /// Its file in the repository, such as `.github/workflows/ci.yml`.
    pub path: String,
}

/// Something that happened to a pull request or issue besides a comment,
/// shown between the comments in its conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEvent {
    /// Who did it, by login; empty when the host does not say.
    pub actor: String,
    /// RFC 3339.
    pub created_at: String,
    pub kind: EventKind,
}

/// What a [`TimelineEvent`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    Labeled(String),
    Unlabeled(String),
    Assigned(String),
    Unassigned(String),
    ReviewRequested(String),
    /// A review that approves, on hosts that list reviews with the events.
    Approved,
    /// A review that asks for changes.
    ChangesRequested,
    Milestoned(String),
    Demilestoned(String),
    Renamed {
        from: String,
        to: String,
    },
    Closed,
    Reopened,
    Merged,
    ForcePushed,
    BranchDeleted,
    Locked,
    Unlocked,
}

impl TimelineEvent {
    /// The event as a phrase that follows the actor's name, such as
    /// "added the bug label".
    #[must_use]
    pub fn describe(&self) -> String {
        match &self.kind {
            EventKind::Labeled(label) => format!("added the {label} label"),
            EventKind::Unlabeled(label) => format!("removed the {label} label"),
            EventKind::Assigned(who) if *who == self.actor => "self-assigned this".to_owned(),
            EventKind::Assigned(who) => format!("assigned {who}"),
            EventKind::Unassigned(who) if *who == self.actor => {
                "removed their assignment".to_owned()
            }
            EventKind::Unassigned(who) => format!("unassigned {who}"),
            EventKind::ReviewRequested(who) => format!("requested a review from {who}"),
            EventKind::Approved => "approved this".to_owned(),
            EventKind::ChangesRequested => "requested changes".to_owned(),
            EventKind::Milestoned(title) => format!("added this to the {title} milestone"),
            EventKind::Demilestoned(title) => {
                format!("removed this from the {title} milestone")
            }
            EventKind::Renamed { from, to } => {
                format!("changed the title from \u{201c}{from}\u{201d} to \u{201c}{to}\u{201d}")
            }
            EventKind::Closed => "closed this".to_owned(),
            EventKind::Reopened => "reopened this".to_owned(),
            EventKind::Merged => "merged this".to_owned(),
            EventKind::ForcePushed => "force-pushed the branch".to_owned(),
            EventKind::BranchDeleted => "deleted the branch".to_owned(),
            EventKind::Locked => "locked the conversation".to_owned(),
            EventKind::Unlocked => "unlocked the conversation".to_owned(),
        }
    }
}

/// One comment in a pull request's or issue's conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comment {
    /// What the host calls it by, to edit or delete it; empty when unknown.
    pub id: String,
    pub author: Person,
    /// Markdown.
    pub body: String,
    /// RFC 3339.
    pub created_at: String,
    /// Reactions people left on it, when the host reports them.
    pub reactions: Vec<Reaction>,
}

/// The reactions a comment can get, as GitHub names them, in the order
/// hosts show them.
pub const REACTIONS: [&str; 8] = [
    "+1", "-1", "laugh", "hooray", "confused", "heart", "rocket", "eyes",
];

/// The emoji for a reaction in [`REACTIONS`].
#[must_use]
pub fn reaction_emoji(content: &str) -> &'static str {
    match content {
        "+1" => "👍",
        "-1" => "👎",
        "laugh" => "😄",
        "hooray" => "🎉",
        "confused" => "😕",
        "heart" => "❤️",
        "rocket" => "🚀",
        "eyes" => "👀",
        _ => "•",
    }
}

/// Counts reactions by their [`REACTIONS`] name, in that order; any other
/// name is left out.
pub(crate) fn count_reactions<'a>(contents: impl IntoIterator<Item = &'a str>) -> Vec<Reaction> {
    let mut counts = [0u32; REACTIONS.len()];
    for content in contents {
        if let Some(i) = REACTIONS.iter().position(|r| *r == content) {
            counts[i] += 1;
        }
    }
    REACTIONS
        .iter()
        .zip(counts)
        .filter(|(_, count)| *count > 0)
        .map(|(content, count)| Reaction {
            content: (*content).to_owned(),
            count,
        })
        .collect()
}

/// How many people left one reaction on a comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    /// One of [`REACTIONS`].
    pub content: String,
    pub count: u32,
}

/// A review comment on one line of a pull request's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineComment {
    pub path: String,
    /// The line in the new file, for an added or unchanged line.
    pub line: Option<u32>,
    /// The line in the old file, for a removed line.
    pub old_line: Option<u32>,
    /// The first new-file line of a comment on several lines, which end at
    /// `line` (or `old_line`).
    pub start_line: Option<u32>,
    /// The first old-file line of a comment on several lines that starts
    /// on a removed line.
    pub old_start_line: Option<u32>,
    pub comment: Comment,
    /// The thread it is in: its first comment's id (a discussion's on
    /// GitLab). Replies share it.
    pub thread: String,
    /// Whether the thread is resolved, when the provider says.
    pub resolved: bool,
}

/// The line of a pull request's diff a new comment is on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineTarget {
    pub path: String,
    /// The path before a rename.
    pub old_path: Option<String>,
    /// The old file's line: set for removed and unchanged lines.
    pub old_line: Option<u32>,
    /// The new file's line: set for added and unchanged lines.
    pub new_line: Option<u32>,
    /// The first line of a comment on several lines, which run from it to
    /// the line above. `None` for a comment on one line.
    pub start: Option<RangeStart>,
}

/// The first line of a comment on several lines of a diff, all in one
/// hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RangeStart {
    /// The old file's line: set for removed and unchanged lines.
    pub old_line: Option<u32>,
    /// The new file's line: set for added and unchanged lines.
    pub new_line: Option<u32>,
    /// Where the first line sits on both sides of the diff, as
    /// `(old, new)`: an added line counts as the old line after it, and a
    /// removed line as the new line after it. GitLab names a range's ends
    /// this way.
    pub start_position: (u32, u32),
    /// Where the last line sits on both sides, the same way.
    pub end_position: (u32, u32),
}

/// A line comment held back to be sent with a review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftComment {
    pub target: LineTarget,
    pub body: String,
}

/// What a review says about a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    Approve,
    RequestChanges,
}

/// What a pull request does to one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileChange {
    Added,
    Removed,
    Modified,
    Renamed,
}

/// One file a pull request changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    /// The path before a rename.
    pub old_path: Option<String>,
    pub change: FileChange,
    pub additions: u32,
    pub deletions: u32,
    /// The unified diff's hunks, without the file's header, when the
    /// provider has them to show: not for a binary or very large file.
    /// GitHub, GitLab and Gitea send them with the file, Bitbucket in the
    /// pull request's diff, and for Azure DevOps, which sends none, they
    /// are made from the file's two blobs.
    pub patch: Option<String>,
}

/// The files a pull request changes, as far as they were read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangedFiles {
    pub files: Vec<ChangedFile>,
    /// Whether the pull request changes more files than these: the host
    /// lists no more, Bonsai read up to [`MOST_CHANGED_FILES`], or the
    /// list wasn't read to its end (see [`Self::unread`]).
    pub more: bool,
    /// Why the files after these weren't read, when a page after the
    /// first got no answer (the network, a rate limit, the host's own
    /// trouble): the pages before it are kept, and `more` is set.
    pub unread: Option<String>,
    /// Why some of these files are without their lines, where the lines
    /// are read a file at a time (Azure DevOps) and a read got no
    /// answer: the files before it have theirs.
    pub lines_unread: Option<String>,
}

/// The most changed files read of a pull request on a host that lists
/// them all: GitLab, Bitbucket, Gitea and Azure DevOps. GitHub lists at
/// most 3,000, and all of those are read.
pub const MOST_CHANGED_FILES: usize = 1000;

/// The signed-in user's latest sent review of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastReview {
    /// The head commit the review was of.
    pub commit: String,
    /// When it was sent (RFC 3339), when the host says.
    pub submitted_at: Option<String>,
}

/// Which of a pull request's files the signed-in user has viewed, as the
/// host keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileViews {
    /// The host's id for the pull request, which marking a file needs.
    pub pull_id: String,
    /// Paths marked viewed.
    pub viewed: Vec<String>,
    /// Paths marked viewed that have changed since, so read as not viewed
    /// (GitHub's "dismissed").
    pub changed: Vec<String>,
}

/// One commit on a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullCommit {
    pub sha: String,
    /// The message's first line.
    pub title: String,
    /// The login, or the author's name when the host doesn't know them.
    pub author: String,
    /// RFC 3339; empty when unknown.
    pub created_at: String,
    pub web_url: Option<String>,
}

/// A pull request's commits, as far as they were read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullCommits {
    /// Oldest first.
    pub commits: Vec<PullCommit>,
    /// Whether the pull request has more commits than these: Bonsai
    /// reads ten pages of them, 1,000 on most hosts.
    pub more: bool,
}

/// The first line of a commit message.
#[must_use]
pub fn commit_title(message: &str) -> String {
    message.lines().next().unwrap_or_default().trim().to_owned()
}

/// `title` with a draft marker such as `Draft: ` or `WIP: ` taken off, or
/// with `prefix` put on, for hosts that mark drafts in the title.
#[must_use]
pub fn draft_title(title: &str, draft: bool, prefix: &str) -> String {
    let mut bare = title.trim_start();
    loop {
        let lower = bare.to_ascii_lowercase();
        let Some(marker) = ["draft:", "wip:", "[draft]", "[wip]", "(draft)", "(wip)"]
            .iter()
            .find(|m| lower.starts_with(*m))
        else {
            break;
        };
        bare = bare[marker.len()..].trim_start();
    }
    if draft {
        format!("{prefix}{bare}")
    } else {
        bare.to_owned()
    }
}

/// Counts the lines a unified diff adds and takes away: `(added, removed)`.
///
/// The diff may be a file's hunks alone, as GitLab sends them and as
/// Gitea's are cut out, or whole files with their headers. A line is told
/// by where it is, not by what it looks like: each hunk's `@@` line says
/// how many lines follow it, so a line taken away that reads `-- note`
/// (written `--- note`) or one added that reads `++i` (written `+++i`) is
/// counted, and a file's `---` and `+++` header, which is outside every
/// hunk, is not.
#[must_use]
pub fn count_lines(patch: &str) -> (u32, u32) {
    /// Where a line is.
    enum At {
        /// Before the first hunk, or after one's last line: a file's
        /// header, or the next hunk's.
        Between,
        /// In a hunk with this many lines of the old file and of the
        /// new still to come.
        Hunk(u32, u32),
        /// In a hunk whose header doesn't say how long it is: every
        /// line up to the next `@@`, or the next file's `diff` line,
        /// is taken as its own.
        Unsized,
    }
    let mut counts = (0, 0);
    let mut at = At::Between;
    let mut hunks = false;
    for line in patch.lines() {
        if matches!(at, At::Between | At::Unsized) && line.starts_with("@@") {
            hunks = true;
            at = match hunk_lengths(line) {
                Some((0, 0)) => At::Between,
                Some((old, new)) => At::Hunk(old, new),
                None => At::Unsized,
            };
            continue;
        }
        let (old, new) = match at {
            At::Between => continue,
            At::Hunk(old, new) => (old, new),
            // No line of a hunk reads `diff …`: each has a sign or a
            // space before it. It opens the next file, whose `---` and
            // `+++` are its header's.
            At::Unsized if line.starts_with("diff ") => {
                at = At::Between;
                continue;
            }
            At::Unsized => (u32::MAX, u32::MAX),
        };
        let (old, new) = match line.as_bytes().first() {
            Some(b'+') => {
                counts.0 += 1;
                (old, new.saturating_sub(1))
            }
            Some(b'-') => {
                counts.1 += 1;
                (old.saturating_sub(1), new)
            }
            // "\ No newline at end of file" is no line of either.
            Some(b'\\') => (old, new),
            // Context; an empty line is context that lost its space.
            _ => (old.saturating_sub(1), new.saturating_sub(1)),
        };
        if matches!(at, At::Hunk(..)) {
            at = if (old, new) == (0, 0) {
                At::Between
            } else {
                At::Hunk(old, new)
            };
        }
    }
    if hunks {
        return counts;
    }
    // No hunk header at all, so nothing says where a line is: one that
    // reads like a file's `---` or `+++` is taken for it, as it was
    // before hunks were counted by their headers.
    patch.lines().fold((0, 0), |(added, removed), line| {
        if line.starts_with('+') && !line.starts_with("+++") {
            (added + 1, removed)
        } else if line.starts_with('-') && !line.starts_with("---") {
            (added, removed + 1)
        } else {
            (added, removed)
        }
    })
}

/// How many lines of the old file and of the new a hunk holds, from its
/// header: `@@ -3,4 +3,5 @@`, where a length left out is 1. `None` for a
/// header that doesn't say, such as a combined diff's `@@@`.
fn hunk_lengths(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.strip_prefix("@@ ")?.split(' ');
    let length = |part: &str, sign: char| -> Option<u32> {
        let range = part.strip_prefix(sign)?;
        match range.split_once(',') {
            Some((start, length)) => {
                start.parse::<u32>().ok()?;
                length.parse().ok()
            }
            None => range.parse::<u32>().ok().map(|_| 1),
        }
    };
    let old = length(parts.next()?, '-')?;
    let new = length(parts.next()?, '+')?;
    parts.next()?.starts_with("@@").then_some((old, new))
}

/// How far one CI check on a commit has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckState {
    /// Queued or running.
    Pending,
    Success,
    Failure,
    /// Skipped, cancelled or neutral: neither passed nor failed.
    Skipped,
    /// Waiting for someone to start it by hand: a GitLab manual job, or a
    /// pipeline stopped at one.
    Manual,
}

/// One CI check (a check run, job or build status) on a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    /// Where its details are.
    pub url: Option<String>,
    /// The CI run it is part of, by the id [`Provider::ci_run_jobs`] and
    /// [`Provider::rerun_ci_run`] know it by: a GitHub Actions workflow
    /// run, a GitLab or Bitbucket pipeline, a Gitea or Forgejo Actions
    /// run, an Azure Pipelines build. `None` for a status some other
    /// service posted, which only its own page shows, and for a job
    /// listed by [`Provider::ci_run_jobs`], whose run was asked for.
    pub run: Option<u64>,
    /// The job's id in its CI run, for reading its log; `None` for a
    /// status that isn't a job Bonsai can read.
    pub job: Option<String>,
}

/// The CI runs of the failed ones of `checks`, each once.
pub(crate) fn failed_runs(checks: &[Check]) -> Vec<u64> {
    let mut runs: Vec<u64> = checks
        .iter()
        .filter(|check| check.state == CheckState::Failure)
        .filter_map(|check| check.run)
        .collect();
    runs.sort_unstable();
    runs.dedup();
    runs
}

/// Why none of a commit's or pull request's failed checks is started
/// again: none is a run of `provider`'s own CI that is `whose`.
pub(crate) fn no_failed_runs<P: Provider + ?Sized>(provider: &P, whose: &str) -> Error {
    Error::Rejected(format!(
        "None of the failed checks are {} runs{whose} Bonsai can start again.",
        provider.kind().name()
    ))
}

/// Starts each of `runs` again, only its failed jobs where the host can:
/// for the hosts that have no call of their own for a commit's failed
/// checks. Every run is tried, whatever came of the ones before it.
/// Returns how many were started, or [`Error::PartlyStarted`] when some
/// couldn't be.
pub(crate) async fn rerun_runs<P: Provider + ?Sized>(
    provider: &P,
    token: &str,
    full_name: &str,
    runs: &[u64],
) -> Result<usize> {
    let mut results = Vec::with_capacity(runs.len());
    for run in runs {
        results.push(provider.rerun_ci_run(token, full_name, *run, true).await);
    }
    started_of(results)
}

/// How many of the runs that were started again did start, from what
/// came of each: [`Error::PartlyStarted`] with the first error when some
/// didn't, or that error itself when there was only one run.
pub(crate) fn started_of(results: Vec<Result<()>>) -> Result<usize> {
    let of = results.len();
    let mut first = None;
    let mut started = 0;
    for result in results {
        match result {
            Ok(()) => started += 1,
            Err(error) => {
                first.get_or_insert(error);
            }
        }
    }
    match first {
        None => Ok(started),
        Some(error) if of == 1 => Err(error),
        Some(error) => Err(Error::PartlyStarted {
            started,
            of,
            error: Box::new(error),
        }),
    }
}

/// Starts the CI runs of the failed ones of `checks` again
/// ([`rerun_runs`]), or says that none can be.
pub(crate) async fn rerun_failed_runs<P: Provider + ?Sized>(
    provider: &P,
    token: &str,
    full_name: &str,
    checks: &[Check],
) -> Result<usize> {
    let runs = failed_runs(checks);
    if runs.is_empty() {
        return Err(no_failed_runs(provider, ""));
    }
    rerun_runs(provider, token, full_name, &runs).await
}

/// What an SSH key added to an account is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyUse {
    /// Pushing and pulling over SSH.
    SignIn,
    /// Pushing and pulling, and showing commits it signs as verified.
    SignInAndSigning,
}

/// How an account is involved in pull requests across every repository it
/// can see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Involvement {
    /// Open pull requests that ask the account for a review.
    ReviewRequested,
    /// Open pull requests the account opened.
    Authored,
}

/// An open pull request in some repository, from a search across all of
/// the account's repositories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvolvedPull {
    /// Such as `owner/name`, or `group/subgroup/name` on GitLab.
    pub repository: String,
    /// The list leaves out the branches, which some searches don't report.
    pub pull: PullRequest,
}

/// One CI run on the repository: a GitHub, Gitea or Forgejo Actions workflow
/// run, or a GitLab or Bitbucket pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiRun {
    pub id: u64,
    /// The workflow's name, or `Pipeline` on GitLab.
    pub name: String,
    /// What it ran for: the commit's first line, or the pipeline's ref.
    pub title: String,
    pub branch: String,
    pub sha: String,
    /// What started it, such as `push` or `pull_request`.
    pub event: String,
    pub state: CheckState,
    /// RFC 3339.
    pub created_at: String,
    pub url: String,
    pub actor: Option<String>,
    /// The run waits for someone to approve a deployment to a protected
    /// environment, as far as the list says: a GitHub run's `waiting`
    /// status. Other hosts say so only in [`Provider::pending_approvals`].
    pub awaiting_approval: bool,
}

/// A deployment a CI run waits on someone to approve: a GitHub
/// environment's required reviewers, a GitLab protected environment's
/// deployment approval or an Azure Pipelines approval check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    /// The host's id for it: the environment's on GitHub, the
    /// deployment's on GitLab, the approval's on Azure DevOps.
    pub id: String,
    /// The environment it deploys to; on Azure DevOps, the stage that
    /// waits.
    pub environment: String,
    /// Whether the signed-in account may approve it; `None` when the host
    /// doesn't say until it's tried.
    pub can_approve: Option<bool>,
    /// The people and teams who may approve it, where the host says.
    pub reviewers: Vec<String>,
}

/// A file a CI run kept: a GitHub, Gitea or Forgejo Actions artifact, a
/// GitLab job's artifacts archive or an Azure Pipelines build artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiArtifact {
    /// The host's id for it: the artifact's on GitHub, the job's on GitLab.
    pub id: String,
    pub name: String,
    /// In bytes, where the host says.
    pub size: Option<u64>,
    /// Deleted after its retention period, so it can't be downloaded.
    pub expired: bool,
    /// RFC 3339: when it is or was deleted, where the host says.
    pub expires_at: Option<String>,
    /// The file name to save it as, such as `coverage.zip`.
    pub file_name: String,
    /// Where it downloads from, when the host gives a link rather than
    /// a call by its id: an Azure Pipelines artifact's `downloadUrl`.
    pub download_url: Option<String>,
}

/// A host's name for something as a file name to offer: no path separators,
/// control characters or leading dots, so it can't name another folder or a
/// hidden file. `fallback` when nothing is left.
pub(crate) fn safe_file_name(name: &str, fallback: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:".contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    let name = name
        .trim()
        .trim_start_matches(['.', '-'])
        .trim_end_matches('.');
    if name.is_empty() {
        fallback.to_owned()
    } else {
        name.to_owned()
    }
}

/// How serious a CI annotation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnnotationLevel {
    Notice,
    Warning,
    Failure,
}

/// A note a CI job left on a line of a file, such as a compiler error: a
/// GitHub check run annotation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiAnnotation {
    /// The id of the job it belongs to, as in [`Check::job`].
    pub job: String,
    /// Relative to the repository's root.
    pub path: String,
    /// 1-based; 0 when it isn't about a line.
    pub start_line: u32,
    pub end_line: u32,
    pub level: AnnotationLevel,
    pub title: Option<String>,
    pub message: String,
}

/// How a pull request is merged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MergeMethod {
    /// A merge commit.
    #[default]
    Merge,
    /// One commit with all the changes.
    Squash,
    /// The commits replayed onto the base (fast-forward on Bitbucket).
    Rebase,
}

/// How to merge a pull request, and what to do around it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeOptions {
    pub method: MergeMethod,
    /// The merge or squash commit's first line; `None` lets the host write
    /// it.
    pub title: Option<String>,
    /// The rest of that commit's message; `None` lets the host write it.
    pub message: Option<String>,
    /// Whether to delete the pull request's branch once it merges (never
    /// a fork's). `Some` is sent as it is, so the host's own setting
    /// doesn't decide instead, except on GitHub, whose repository setting
    /// can't be overridden (see [`Provider::keeps_branch_when_asked`]).
    /// `None` leaves it out, so the pull request's own choice stands: a
    /// fork's author may have asked to delete their branch.
    pub delete_branch: Option<bool>,
    /// The head commit the merge is for: the host refuses, with
    /// [`Error::HeadMoved`], when the branch has moved on since.
    pub expected_head: Option<String>,
}

impl MergeOptions {
    #[must_use]
    pub fn new(method: MergeMethod) -> Self {
        Self {
            method,
            ..Self::default()
        }
    }

    /// The whole commit message, title and body, for hosts that take one
    /// field; `None` when neither is set.
    #[must_use]
    pub fn full_message(&self) -> Option<String> {
        let title = self.title.as_deref().map_or_default(str::trim);
        let body = self.message.as_deref().map_or_default(str::trim);
        match (title.is_empty(), body.is_empty()) {
            (true, true) => None,
            (false, true) => Some(title.to_owned()),
            (true, false) => Some(body.to_owned()),
            (false, false) => Some(format!("{title}\n\n{body}")),
        }
    }

    /// Whether the merge makes a commit whose message can be chosen: a
    /// rebase replays the branch's own.
    #[must_use]
    pub fn writes_commit(&self) -> bool {
        self.method != MergeMethod::Rebase
    }
}

/// An issue to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewIssue {
    pub title: String,
    /// Markdown, possibly empty.
    pub body: String,
}

/// A release to publish for a tag that is already on the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRelease {
    pub tag: String,
    pub name: String,
    /// Markdown, possibly empty.
    pub body: String,
    /// Saved but not published (GitHub only).
    pub draft: bool,
    /// Marked as not ready for production (GitHub only).
    pub prerelease: bool,
}

/// A published release.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Release {
    /// The host's id for it: GitHub and Gitea have one, GitLab names
    /// releases by their tag.
    pub id: Option<u64>,
    pub tag: String,
    pub name: String,
    pub web_url: String,
    /// Its notes, in Markdown.
    pub body: String,
    pub draft: bool,
    pub prerelease: bool,
    /// RFC 3339: when it was published, or created for a draft.
    pub published_at: Option<String>,
    pub author: Option<String>,
    pub assets: Vec<ReleaseAsset>,
    /// Where its files are uploaded (GitHub's `upload_url` template).
    pub upload_url: Option<String>,
}

/// New title, notes and flags for a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseEdit {
    pub name: String,
    /// Markdown, possibly empty.
    pub body: String,
    /// Left a draft, or published when `false` (GitHub and Gitea only).
    pub draft: bool,
    /// Marked as not ready for production (GitHub and Gitea only).
    pub prerelease: bool,
}

/// A file to attach to a release. It is sent from disk as it is read, not
/// held in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetUpload {
    /// The file name it gets on the host.
    pub name: String,
    pub content_type: String,
    /// The local file, by its absolute path.
    pub path: std::path::PathBuf,
}

/// Where a file attached to a comment or description goes: a pull request
/// or issue that exists, or one still being written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttachTo {
    Item(ItemKind, u64),
    New(ItemKind),
}

impl AttachTo {
    #[must_use]
    pub fn kind(self) -> ItemKind {
        match self {
            Self::Item(kind, _) | Self::New(kind) => kind,
        }
    }
}

/// Whether a file name is an image a Markdown view can show inline.
#[must_use]
pub fn is_image_name(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map_or_else(String::new, |(_, e)| e.to_ascii_lowercase());
    matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "ico"
    )
}

/// The Markdown that shows an uploaded file at `url`: an image inline, any
/// other file as a link named for it.
#[must_use]
pub fn attachment_markdown(name: &str, url: &str) -> String {
    let mut label = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '[' | ']' | '\\' | '*' | '_' | '`') {
            label.push('\\');
        }
        if !c.is_control() {
            label.push(c);
        }
    }
    // A URL with spaces or parentheses goes in angle brackets.
    let url = if url.contains([' ', '(', ')']) {
        format!("<{url}>")
    } else {
        url.to_owned()
    };
    if is_image_name(name) {
        format!("![{label}]({url})")
    } else {
        format!("[{label}]({url})")
    }
}

/// The largest image a comment shows inline; a bigger one shows as a link.
pub(crate) const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// An image's bytes, refused when there are too many to show.
pub(crate) fn image_bytes(body: Vec<u8>) -> Result<Vec<u8>> {
    if body.len() > MAX_IMAGE_BYTES {
        return Err(Error::Rejected(
            "The image is too large to show.".to_owned(),
        ));
    }
    Ok(body)
}

/// A request for an image's bytes, which the client stops reading past the
/// most that is shown, so a huge file is never held in memory.
pub(crate) fn image_request(url: impl Into<String>) -> crate::Request {
    crate::Request::get(url).at_most(MAX_IMAGE_BYTES as u64)
}

/// Whether `url` is on `host` (`host` may carry a port), over HTTPS, and
/// names a path as it is written: see [`path_on_host`].
#[must_use]
pub fn url_on_host(url: &str, host: &str) -> bool {
    path_on_host(url, host).is_some()
}

/// The path of `url` (from its first `/`, without any query or fragment)
/// when it is on `host` over HTTPS, which is how every host is reached: a
/// plain `http://` address would send what goes with the request, such as
/// the account's token, in the clear. `host` may carry a port, and must be
/// the whole authority, so a user name before it or another port is
/// another host. `None` too for a path with `.` or `..` segments (written
/// out or percent-encoded), which a client or server would resolve to a
/// path other than the one checked, and for an address with a backslash,
/// white space or a control character, which clients read differently.
#[must_use]
pub fn path_on_host<'a>(url: &'a str, host: &str) -> Option<&'a str> {
    let rest = url.strip_prefix("https://")?;
    if url
        .chars()
        .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(end);
    if !authority.eq_ignore_ascii_case(host) {
        return None;
    }
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    let dots = path.split('/').any(|segment| {
        let segment = segment.replace("%2e", ".").replace("%2E", ".");
        segment == "." || segment == ".."
    });
    (!dots).then_some(path)
}

/// A file attached to a release.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    /// In bytes, where the host says.
    pub size: Option<u64>,
    pub downloads: Option<u64>,
}

/// A pull request to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPullRequest {
    pub title: String,
    pub body: String,
    /// The branch with the changes. Empty when a host search left the
    /// branches out: [`Provider::pull_request`] reads them.
    pub head: String,
    /// The fork the head branch is in (`owner/name`), when it isn't in the
    /// repository itself.
    pub head_repo: Option<String>,
    pub base: String,
    pub draft: bool,
}

impl NewPullRequest {
    /// The head as GitHub and Gitea name a fork's branch: `owner:branch`.
    #[must_use]
    pub fn qualified_head(&self) -> String {
        match self
            .head_repo
            .as_deref()
            .and_then(|repo| repo.split_once('/'))
        {
            Some((owner, _)) => format!("{owner}:{}", self.head),
            None => self.head.clone(),
        }
    }
}

/// What a provider can do, so the UI hides what it can't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Capabilities {
    pub search: bool,
    pub create: bool,
    pub create_in_organization: bool,
    /// Whether pull requests and issues carry labels.
    pub labels: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Could not reach {host}: {message}")]
    Network { host: String, message: String },
    #[error("The sign-in has expired or was revoked. Sign in to {0} again.")]
    Unauthorized(String),
    /// The host limits requests; with when it says to ask again, in
    /// seconds since the epoch, where it says.
    #[error("{}", crate::token::rate_limit_text(.0, *.1, crate::token::now()))]
    RateLimited(String, Option<u64>),
    #[error("Not found, or this account can't see it.")]
    NotFound,
    /// The server refused the request and said why, such as a name that is
    /// already taken.
    #[error("{0}")]
    Rejected(String),
    #[error("{host} answered with HTTP {status}.")]
    Status { host: String, status: u16 },
    #[error("Unexpected response from {host}: {message}")]
    Parse { host: String, message: String },
    /// A merge for a head commit the branch has since moved on from.
    #[error(
        "The branch has moved since you looked: it has new commits. Review them, then merge again."
    )]
    HeadMoved,
    /// The token lacks a scope the request needs: any one of `scopes`.
    #[error(
        "This token doesn't have the {} scope this needs. Add it to the token on {host}, or create a new token with it.",
        crate::token::either(scopes)
    )]
    MissingScope { host: String, scopes: Vec<String> },
    /// A GitHub fine-grained token lacks a permission the request needs:
    /// any one of `permissions`, each in words such as "Contents (write)".
    #[error(
        "This fine-grained token doesn't have the {} permission this needs. Edit the token on {host} to grant it.",
        crate::token::either(permissions)
    )]
    MissingPermission {
        host: String,
        permissions: Vec<String>,
    },
    /// The organization uses SAML single sign-on and the token isn't
    /// authorized for it yet; `url` is where to authorize it, when the host
    /// gave one.
    #[error("{}", crate::token::sso_text(host, url.as_deref()))]
    SsoRequired { host: String, url: Option<String> },
    /// A review that goes to the host in parts (its line comments one at
    /// a time, then its verdict) failed part-way with `error`: the first
    /// `sent` of its line comments are on the pull request, and nothing
    /// after them is. Sending the whole review again would post those a
    /// second time.
    #[error("{error}")]
    PartlySent { sent: usize, error: Box<Error> },
    /// Failed CI runs were started again one at a time, and `error`
    /// stopped some: `started` of the `of` tried are running, the first
    /// that couldn't be said `error`.
    #[error("Started {started} of {of} failed runs again. {error}")]
    PartlyStarted {
        started: usize,
        of: usize,
        error: Box<Error>,
    },
}

impl Error {
    /// For rate limits: when the limit resets, in seconds since the epoch.
    #[must_use]
    pub fn retry_at(&self) -> Option<u64> {
        match self {
            Self::RateLimited(_, at) => *at,
            Self::PartlySent { error, .. } | Self::PartlyStarted { error, .. } => error.retry_at(),
            _ => None,
        }
    }

    /// How many failed CI runs were started again before this stopped
    /// the rest ([`Self::PartlyStarted`]): their checks are worth
    /// reading again.
    #[must_use]
    pub fn runs_started(&self) -> usize {
        match self {
            Self::PartlyStarted { started, .. } => *started,
            _ => 0,
        }
    }

    /// Whether a request that failed this way got no answer about what
    /// it asked for: the host couldn't be reached, is limiting requests,
    /// had trouble of its own, or refused the sign-in. Asked again later
    /// it may answer, so what was known before still stands. Anything
    /// else is the host's answer: not there (404), not for this account
    /// (403, a missing scope), or something that can't be read.
    #[must_use]
    pub fn is_no_answer(&self) -> bool {
        match self {
            Self::Network { .. } | Self::RateLimited(..) | Self::Unauthorized(_) => true,
            Self::Status { status, .. } => {
                !(400..500).contains(status) || matches!(status, 408 | 429)
            }
            Self::PartlySent { error, .. } | Self::PartlyStarted { error, .. } => {
                error.is_no_answer()
            }
            _ => false,
        }
    }

    /// Whether the client gave up on an answer longer than the request
    /// wanted ([`crate::Request::at_most`]): its error is then
    /// [`crate::TOO_LARGE`] and nothing else.
    #[must_use]
    pub fn is_too_large(&self) -> bool {
        matches!(self, Self::Network { message, .. } if message == crate::TOO_LARGE)
    }

    /// `error`, which stopped a review sent in parts after `sent` of its
    /// line comments had gone: itself when none had.
    #[must_use]
    pub fn after_sending(sent: usize, error: Self) -> Self {
        match error {
            // Already counted, by a part that sends in parts itself.
            Self::PartlySent { sent: more, error } => Self::PartlySent {
                sent: sent + more,
                error,
            },
            error if sent == 0 => error,
            error => Self::PartlySent {
                sent,
                error: Box::new(error),
            },
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A pull request's conversation and the comments on its diff's lines,
/// read together (see [`Provider::comments_with_line_comments`]).
pub type Discussion = (Vec<Comment>, Vec<LineComment>);

/// A Git hosting provider's API, for one host.
pub trait Provider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    fn capabilities(&self) -> Capabilities;

    /// The account the token belongs to.
    fn current_user<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Account>>;

    /// What the host says about the token: its kind, scopes and expiry,
    /// and what Bonsai can't do with it. Hosts that don't say report
    /// [`crate::TokenInfo::unknown`].
    fn token_info<'a>(&'a self, _token: &'a str) -> BoxFuture<'a, Result<crate::TokenInfo>> {
        Box::pin(async { Ok(crate::TokenInfo::unknown(self.kind())) })
    }

    /// Repositories the account owns, collaborates on, or sees through its
    /// organizations, most recently updated first.
    fn repositories<'a>(
        &'a self,
        token: &'a str,
        query: &'a RepositoryQuery,
    ) -> BoxFuture<'a, Result<Page<RemoteRepository>>>;

    fn repository<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteRepository>>;

    fn create_repository<'a>(
        &'a self,
        token: &'a str,
        new: &'a NewRepository,
    ) -> BoxFuture<'a, Result<RemoteRepository>>;

    /// The user name Git sends with a token over HTTPS.
    fn git_username(&self, account: &Account) -> String;

    /// Pull requests into `full_name`, most recently updated first.
    fn pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<PullRequest>>>;

    /// Issues of `full_name`, most recently updated first. [`Error::NotFound`]
    /// when the repository has no issue tracker.
    fn issues<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<Issue>>>;

    /// Whether [`Self::pull_requests`] or [`Self::issues`] search the host
    /// for [`ItemQuery::search`]. One that can't lists as if there were no
    /// search, and the app filters what it has loaded.
    fn searches_items(&self, _kind: ItemKind) -> bool {
        false
    }

    /// Pull request `number`, in full: for a search result whose branches
    /// the host left out.
    fn pull_request<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async { Err(Error::NotFound) })
    }

    fn create_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewPullRequest,
    ) -> BoxFuture<'a, Result<PullRequest>>;

    /// The conversation on a pull request or issue, oldest first, leaving
    /// out ones the provider wrote itself. A long one is read a page at a
    /// time up to a limit, keeping the first page and the newest.
    fn comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<Comment>>>;

    /// Merges a pull request as `options` say. Returns a note when the
    /// merge went through but something around it didn't, such as a branch
    /// that couldn't be deleted.
    fn merge_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        options: &'a MergeOptions,
    ) -> BoxFuture<'a, Result<Option<String>>>;

    fn create_issue<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewIssue,
    ) -> BoxFuture<'a, Result<Issue>>;

    /// Whether the host has an issue tracker to list and open issues in:
    /// Bitbucket Cloud no longer does.
    fn has_issues(&self) -> bool {
        true
    }

    /// Whether the host has releases: GitHub and GitLab do, Bitbucket
    /// doesn't.
    fn supports_releases(&self) -> bool {
        false
    }

    /// Whether a release can be a draft or a pre-release (GitHub).
    fn release_flags(&self) -> bool {
        false
    }

    /// Publishes a release for a tag already pushed to the remote.
    fn create_release<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _new: &'a NewRelease,
    ) -> BoxFuture<'a, Result<Release>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no releases."))) })
    }

    /// The repository's releases, newest first: the first 30.
    fn releases<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Release>>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no releases."))) })
    }

    /// Deletes a release. Its tag stays.
    fn delete_release<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _release: &'a Release,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no releases."))) })
    }

    /// Changes a release's title and notes, and on hosts with
    /// [`Provider::release_flags`] whether it is a draft (publishing it
    /// when that goes off) or a pre-release.
    fn update_release<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _release: &'a Release,
        _edit: &'a ReleaseEdit,
    ) -> BoxFuture<'a, Result<Release>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no releases."))) })
    }

    /// Whether the host writes release notes itself (GitHub).
    fn can_generate_release_notes(&self) -> bool {
        false
    }

    /// Release notes the host writes for `tag`: the pull requests and
    /// contributors since the previous release. Nothing is saved.
    fn generate_release_notes<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _tag: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't write release notes."
            )))
        })
    }

    /// Whether files can be attached to a release (GitHub, Gitea and
    /// GitLab).
    fn can_upload_release_assets(&self) -> bool {
        false
    }

    /// Attaches a file to a release.
    fn upload_release_asset<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _release: &'a Release,
        _file: AssetUpload,
    ) -> BoxFuture<'a, Result<ReleaseAsset>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't attach files to releases here."
            )))
        })
    }

    /// Whether files can be attached to a comment or description written
    /// for `to`: GitLab and Azure DevOps anywhere, Gitea and Forgejo only on
    /// a pull request or issue that exists. GitHub and Bitbucket have no API
    /// for it.
    fn can_upload_attachments(&self, _to: AttachTo) -> bool {
        false
    }

    /// The largest file the host takes by default, in bytes, checked before
    /// an upload starts. A server set up to take less says so when asked.
    fn attachment_limit(&self) -> Option<u64> {
        None
    }

    /// Uploads a file for a comment or description written for `to`, and
    /// returns the Markdown that shows it, to put in the text.
    fn upload_attachment<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _to: AttachTo,
        _file: AssetUpload,
    ) -> BoxFuture<'a, Result<String>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't take attached files from Bonsai."
            )))
        })
    }

    /// The bytes of an image a comment or description shows, read with the
    /// account's sign-in when it is the host's own (an upload). An image
    /// from anywhere else is refused, and shows as a link.
    fn fetch_image<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _url: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async { Err(Error::NotFound) })
    }

    /// Reviews a pull request: approves it, or asks for changes with `body`
    /// saying what. GitLab asks for changes from 19.2.
    fn review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        verdict: Verdict,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>>;

    /// Whether [`Provider::review`] can ask for changes.
    fn can_request_changes(&self) -> bool {
        true
    }

    /// Whether one line comment can cover several lines
    /// ([`LineTarget::start`]): GitHub, GitLab, Bitbucket and Azure
    /// DevOps. On Gitea a comment is on one line, and a range's start is
    /// left out.
    fn can_comment_on_line_ranges(&self) -> bool {
        false
    }

    /// Sends a review of a pull request at `head_sha`, its head commit: the
    /// line comments held back for it, then the verdict with `body`, or
    /// just `body` as a comment when there is no verdict. Hosts with a
    /// review API send it all at once. Sent in parts, a failure
    /// after some line comments had gone is [`Error::PartlySent`].
    #[allow(clippy::too_many_arguments)]
    fn submit_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        head_sha: &'a str,
        verdict: Option<Verdict>,
        body: &'a str,
        comments: &'a [DraftComment],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // In parts: what stops it part-way says how many comments
            // had gone, so they aren't sent again with the rest.
            for (sent, comment) in comments.iter().enumerate() {
                self.add_line_comment(
                    token,
                    full_name,
                    number,
                    head_sha,
                    &comment.target,
                    &comment.body,
                )
                .await
                .map_err(|error| Error::after_sending(sent, error))?;
            }
            match verdict {
                Some(verdict) => self.review(token, full_name, number, verdict, body).await,
                None if body.trim().is_empty() => Ok(()),
                None => self
                    .add_comment(token, full_name, ItemKind::PullRequest, number, body)
                    .await
                    .map(|_| ()),
            }
            .map_err(|error| Error::after_sending(comments.len(), error))
        })
    }

    /// Whether [`Self::reply_to_thread`] works on this host: where it
    /// can't, Reply isn't offered.
    fn can_reply_to_threads(&self) -> bool {
        true
    }

    /// Whether [`Self::set_thread_resolved`] works on this host: where it
    /// can't, Resolve isn't offered.
    fn can_resolve_threads(&self) -> bool {
        true
    }

    /// Review comments on lines of a pull request's diff, oldest first; a
    /// long list keeps its first page and the newest.
    fn line_comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<LineComment>>>;

    /// A pull request's conversation ([`Self::comments`]) and the
    /// comments on its diff's lines ([`Self::line_comments`]) from one
    /// read, on a host that lists both at one place (Bitbucket, Azure
    /// DevOps): asking for each by itself reads that place twice.
    /// `None` on a host that lists them apart.
    fn comments_with_line_comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> Option<BoxFuture<'a, Result<Discussion>>> {
        let _ = (token, full_name, number);
        None
    }

    /// Comments on one line of a pull request's diff at `head_sha`, its
    /// head commit.
    fn add_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        head_sha: &'a str,
        target: &'a LineTarget,
        body: &'a str,
    ) -> BoxFuture<'a, Result<LineComment>>;

    /// Replies in a line comment's thread.
    fn reply_to_thread<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        thread: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<Comment>>;

    /// Resolves a line comment thread, or reopens it.
    fn set_thread_resolved<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        thread: &'a str,
        resolved: bool,
    ) -> BoxFuture<'a, Result<()>>;

    /// The files a pull request changes, every page of them up to
    /// [`MOST_CHANGED_FILES`] (on GitHub the 3,000 it lists at most), and
    /// whether there are more than those.
    fn changed_file_list<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<ChangedFiles>>;

    /// The files of [`Self::changed_file_list`] alone.
    fn changed_files<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<ChangedFile>>> {
        Box::pin(async move {
            Ok(self
                .changed_file_list(token, full_name, number)
                .await?
                .files)
        })
    }

    /// Whether the host keeps which of a pull request's files the
    /// signed-in user has marked viewed: GitHub does. Elsewhere Bonsai
    /// keeps them on this Mac.
    fn can_sync_viewed(&self) -> bool {
        false
    }

    /// Which of a pull request's files the signed-in user has marked
    /// viewed on the host.
    fn viewed_files<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<FileViews>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} doesn't keep which files you viewed."
            )))
        })
    }

    /// Marks a file of the pull request [`FileViews::pull_id`] names
    /// viewed on the host, or not viewed.
    fn set_file_viewed<'a>(
        &'a self,
        _token: &'a str,
        _pull_id: &'a str,
        _path: &'a str,
        _viewed: bool,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} doesn't keep which files you viewed."
            )))
        })
    }

    /// `username`'s latest review of a pull request, when the host says
    /// which commit a review was of. `None` when they haven't reviewed it.
    fn last_review<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _username: &'a str,
    ) -> BoxFuture<'a, Result<Option<LastReview>>> {
        Box::pin(async { Ok(None) })
    }

    /// What happened to a pull request or issue besides comments, such as
    /// labels, assignments, renames and state changes, oldest first. Hosts
    /// that do not report them give none.
    fn events<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _kind: ItemKind,
        _number: u64,
    ) -> BoxFuture<'a, Result<Vec<TimelineEvent>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// A pull request's commits, oldest first, and whether there are
    /// more than were read; a long list keeps its newest (on GitHub and
    /// Gitea, its first page too).
    fn pull_commit_list<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullCommits>>;

    /// The commits of [`Self::pull_commit_list`] alone.
    fn pull_commits<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<PullCommit>>> {
        Box::pin(async move {
            Ok(self
                .pull_commit_list(token, full_name, number)
                .await?
                .commits)
        })
    }

    /// Whether [`Self::commit_pull_requests`] can find the pull requests
    /// that hold a commit. Every host can, Gitea and Forgejo only from the
    /// commit a pull request was merged as.
    fn can_find_commit_pulls(&self) -> bool {
        false
    }

    /// The pull requests into `full_name` that hold commit `sha`: ones it
    /// is in, or that merged it. A commit the host hasn't seen, or that no
    /// pull request holds, has none.
    fn commit_pull_requests<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<PullRequest>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// The CI checks on a commit, by name.
    fn checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Check>>>;

    /// The CI checks on pull request `number`, whose head commit is `sha`.
    /// Most hosts report them on the head commit; Azure DevOps builds a
    /// pull request's merge with its target branch instead.
    fn pull_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _number: u64,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        self.checks(token, full_name, sha)
    }

    /// Whether failed checks can be started again from Bonsai: the ones
    /// that are runs of the host's own CI can, on every host.
    fn can_rerun_checks(&self) -> bool {
        false
    }

    /// What the button that starts failed checks again says: the host's
    /// own words for what it starts. Most run a run's failed jobs again;
    /// one that can only start the whole run again says so.
    fn rerun_checks_label(&self) -> &'static str {
        "Re-run Failed Jobs"
    }

    /// Starts the failed CI runs on a commit again. Returns how many runs
    /// were started; when only some could be, [`Error::PartlyStarted`].
    fn rerun_failed_checks<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} checks can't be run again from Bonsai."
            )))
        })
    }

    /// Starts the failed CI runs of pull request `number`, whose head
    /// commit is `sha`, again: those of [`Self::pull_checks`] that are
    /// the pull request's own, not every failed run that happens to be
    /// on its head commit. Returns how many runs were started; when
    /// only some could be, [`Error::PartlyStarted`].
    fn rerun_failed_pull_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _number: u64,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        self.rerun_failed_checks(token, full_name, sha)
    }

    /// Whether open pull requests across all repositories can be listed by
    /// how the account is involved: GitHub, GitLab and Gitea can, and
    /// Bitbucket can list the account's own.
    fn can_list_involved(&self) -> bool {
        false
    }

    /// Whether [`Provider::involved_pull_requests`] can list the pull
    /// requests that ask the account for a review, not only the ones it
    /// opened. Bitbucket has no search for them across repositories.
    fn can_list_review_requests(&self) -> bool {
        self.can_list_involved()
    }

    /// Open pull requests across the account's repositories that ask it
    /// for a review, or that it opened, most recently updated first.
    fn involved_pull_requests<'a>(
        &'a self,
        _token: &'a str,
        _involvement: Involvement,
    ) -> BoxFuture<'a, Result<Vec<InvolvedPull>>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't list pull requests across repositories yet."
            )))
        })
    }

    /// Whether the remote browser can look beyond the account's own
    /// repositories, with [`Self::discover_repositories`]: its starred
    /// ones, a search of the whole host, and one organization's. GitHub,
    /// GitLab and Gitea can.
    fn can_discover(&self) -> bool {
        false
    }

    /// The organizations (groups on GitLab) the account belongs to, by
    /// path, for [`RepositoryScope::Organization`].
    fn organizations<'a>(&'a self, _token: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Repositories in `scope` matching `query`. Hosts that can't
    /// [discover](Self::can_discover) list only [`RepositoryScope::Mine`].
    fn discover_repositories<'a>(
        &'a self,
        token: &'a str,
        scope: &'a RepositoryScope,
        query: &'a RepositoryQuery,
    ) -> BoxFuture<'a, Result<Page<RemoteRepository>>> {
        let name = self.kind().name();
        Box::pin(async move {
            if *scope != RepositoryScope::Mine {
                return Err(Error::Rejected(format!(
                    "Bonsai can only list your own repositories on {name}."
                )));
            }
            self.repositories(token, query).await
        })
    }

    /// Whether an SSH public key can be added to the account from Bonsai:
    /// GitHub, GitLab and Gitea can.
    fn can_add_ssh_key(&self) -> bool {
        false
    }

    /// Adds `key` (a whole public key line) to the signed-in account under
    /// `title`, so Git over SSH can use it, and for signing too if asked.
    fn add_ssh_key<'a>(
        &'a self,
        _token: &'a str,
        _title: &'a str,
        _key: &'a str,
        _usage: KeyUse,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't add SSH keys from Bonsai yet."
            )))
        })
    }

    /// Whether the repository's CI runs can be listed, run again and
    /// cancelled from Bonsai: GitHub Actions, GitLab pipelines, Bitbucket
    /// Pipelines and Gitea and Forgejo Actions can (how much of it depends on
    /// the Gitea or Forgejo version).
    fn can_list_runs(&self) -> bool {
        false
    }

    /// The latest CI runs, newest first, on one branch or all of them.
    fn ci_runs<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<CiRun>>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI runs can't be listed from Bonsai."
            )))
        })
    }

    /// The jobs in one CI run.
    fn ci_run_jobs<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _id: u64,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI runs can't be read from Bonsai."
            )))
        })
    }

    /// The log of one job in a CI run, as the CI service prints it.
    fn ci_job_log<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _run: u64,
        _job: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI logs can't be read from Bonsai."
            )))
        })
    }

    /// Starts a finished CI run again: only its failed jobs, or all of them.
    fn rerun_ci_run<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _id: u64,
        _failed_only: bool,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI runs can't be run again from Bonsai."
            )))
        })
    }

    /// Whether a CI run's artifacts can be listed and downloaded: GitHub,
    /// Gitea and Forgejo Actions artifacts, GitLab job artifacts and Azure
    /// Pipelines build artifacts can. Bitbucket Pipelines has no API for
    /// them.
    fn can_list_artifacts(&self) -> bool {
        false
    }

    /// The files a CI run kept, by name.
    fn ci_artifacts<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiArtifact>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Downloads an artifact to `dest`, streamed to disk rather than held
    /// in memory.
    fn download_ci_artifact<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _artifact: &'a CiArtifact,
        _dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI artifacts can't be downloaded from Bonsai."
            )))
        })
    }

    /// Whether failed CI jobs' annotations can be read: GitHub check run
    /// annotations can.
    fn can_read_annotations(&self) -> bool {
        false
    }

    /// The annotations on a CI run's failed jobs.
    fn ci_annotations<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiAnnotation>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Whether CI can be started by hand from Bonsai: GitHub, Gitea and
    /// Forgejo Actions workflows that allow it, GitLab pipelines and Bitbucket
    /// Pipelines.
    fn can_start_runs(&self) -> bool {
        false
    }

    /// The workflows that can be started by hand. GitLab and Bitbucket
    /// have one pipeline.
    fn workflows<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Workflow>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Whether a run can be started with free-form variables, beyond the
    /// inputs its file declares: GitLab pipeline variables can.
    fn can_set_run_variables(&self) -> bool {
        false
    }

    /// Starts a workflow on a branch, with values for the inputs its file
    /// declares (see [`crate::workflow_inputs`]) and any variables.
    fn start_run<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _workflow: &'a str,
        _branch: &'a str,
        _inputs: &'a RunInputs,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI can't be started from Bonsai."
            )))
        })
    }

    /// Whether a job waiting to be started by hand ([`CheckState::Manual`])
    /// can be started from Bonsai: GitLab manual jobs can.
    fn can_play_jobs(&self) -> bool {
        false
    }

    /// Starts a job that waits to be started by hand, by its
    /// [`Check::job`] id.
    fn play_ci_job<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _job: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} jobs can't be started by hand from Bonsai."
            )))
        })
    }

    /// Whether runs waiting on a deployment approval can be approved or
    /// rejected from Bonsai: GitHub environments with required reviewers,
    /// GitLab protected environments with deployment approvals (Premium)
    /// and Azure Pipelines approval checks can. Gitea, Forgejo and
    /// Bitbucket have no such API.
    fn can_approve_deployments(&self) -> bool {
        false
    }

    /// The deployments CI run `run` waits on someone to approve.
    fn pending_approvals<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _run: u64,
    ) -> BoxFuture<'a, Result<Vec<PendingApproval>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Approves or rejects the pending deployments `approvals` of CI run
    /// `run`, with a comment the host keeps beside the decision.
    fn review_deployments<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _run: u64,
        _approvals: &'a [PendingApproval],
        _approve: bool,
        _comment: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} deployments can't be approved from Bonsai."
            )))
        })
    }

    /// Stops a queued or running CI run.
    fn cancel_ci_run<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _id: u64,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} CI runs can't be cancelled from Bonsai."
            )))
        })
    }

    /// Whether reviewers can be asked for on a pull request from Bonsai.
    fn can_request_reviewers(&self) -> bool {
        false
    }

    /// Whether listed pull requests say who was asked to review them.
    /// Bitbucket only says on each pull request's own page.
    fn lists_reviewers(&self) -> bool {
        true
    }

    /// The people who can be asked to review a repository's pull requests,
    /// the first 100.
    fn reviewer_candidates<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Person>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Asks `reviewers` to review a pull request, keeping the reviewers
    /// already asked. Teams only where [`Provider::can_request_team_reviews`].
    fn request_reviewers<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _reviewers: &'a [Reviewer],
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} reviewers can't be asked for from Bonsai."
            )))
        })
    }

    /// Whether teams can be asked to review: GitHub's and Gitea's
    /// organization teams.
    fn can_request_team_reviews(&self) -> bool {
        false
    }

    /// The teams that can be asked to review a repository's pull requests,
    /// as [`Reviewer::Team`]s.
    fn reviewer_teams<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Reviewer>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Who was asked to review pull request `number` or has reviewed it,
    /// and where each review stands; `None` from a host that doesn't say,
    /// where the pull request's own [`PullRequest::reviewers`] stand in.
    fn reviewer_states<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<ReviewerStatus>>>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether a reviewer can be taken off a pull request from Bonsai.
    fn can_remove_reviewers(&self) -> bool {
        false
    }

    /// Takes `reviewer` off pull request `number`, keeping the others.
    fn remove_reviewer<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} reviewers can't be removed from Bonsai."
            )))
        })
    }

    /// Whether someone who has reviewed can be asked to review again:
    /// GitHub, GitLab, Gitea and Forgejo.
    fn can_rerequest_reviews(&self) -> bool {
        false
    }

    /// Asks `reviewer`, who has reviewed pull request `number`, to review
    /// it again.
    fn rerequest_review<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't ask for a review again from Bonsai."
            )))
        })
    }

    /// Whether an approval or change request can be dismissed: GitHub,
    /// Gitea and Forgejo.
    fn can_dismiss_reviews(&self) -> bool {
        false
    }

    /// Dismisses the review with `review_id` ([`ReviewerStatus::review_id`])
    /// on pull request `number`, saying why in `message`.
    fn dismiss_review<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _review_id: &'a str,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} reviews can't be dismissed from Bonsai."
            )))
        })
    }

    /// Whether pull requests and issues can be assigned from Bonsai.
    fn can_assign(&self) -> bool {
        false
    }

    /// Assigns a pull request or issue to exactly `usernames`, taking it
    /// off anyone left out.
    fn set_assignees<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _kind: ItemKind,
        _number: u64,
        _usernames: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} items can't be assigned from Bonsai."
            )))
        })
    }

    /// Whether reactions can be left on conversation comments from Bonsai.
    fn can_react(&self) -> bool {
        false
    }

    /// Leaves the reaction `content` ([`REACTIONS`]) on the conversation
    /// comment with `id` on pull request or issue `number`, or takes it
    /// back if `me` already left it. Returns whether it is now there.
    #[allow(clippy::too_many_arguments)]
    fn toggle_reaction<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _kind: ItemKind,
        _number: u64,
        _id: &'a str,
        _content: &'a str,
        _me: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} reactions can't be left from Bonsai."
            )))
        })
    }

    /// Whether review comments on a pull request's lines can be edited and
    /// deleted from Bonsai.
    fn can_edit_line_comments(&self) -> bool {
        false
    }

    /// Replaces the Markdown of the line comment with `id` on pull request
    /// `number`.
    fn edit_line_comment<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _id: &'a str,
        _body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} line comments can't be edited from Bonsai."
            )))
        })
    }

    /// Deletes the line comment with `id` on pull request `number`.
    fn delete_line_comment<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} line comments can't be deleted from Bonsai."
            )))
        })
    }

    /// Whether conversation comments can be edited and deleted from
    /// Bonsai.
    fn can_edit_comments(&self) -> bool {
        false
    }

    /// Replaces the Markdown of the conversation comment with `id`
    /// ([`Comment::id`]) on a pull request or issue.
    fn edit_comment<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _kind: ItemKind,
        _number: u64,
        _id: &'a str,
        _body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} comments can't be edited from Bonsai."
            )))
        })
    }

    /// Deletes the conversation comment with `id` on a pull request or
    /// issue.
    fn delete_comment<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _kind: ItemKind,
        _number: u64,
        _id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} comments can't be deleted from Bonsai."
            )))
        })
    }

    /// Whether the account's notifications for a repository can be listed
    /// and marked read: GitHub, GitLab (to-dos) and Gitea can, and
    /// Bitbucket and Azure DevOps from pull requests (see
    /// [`Provider::keeps_read_state`]).
    fn can_list_notifications(&self) -> bool {
        false
    }

    /// The account's unread notifications for a repository, newest first:
    /// the first 50.
    fn notifications<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Notification>>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no notifications."))) })
    }

    /// Marks one notification read, or a to-do done.
    fn mark_notification_read<'a>(
        &'a self,
        _token: &'a str,
        _id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no notifications."))) })
    }

    /// Whether the account's whole inbox, every repository's, can be read
    /// in one go and marked read at once: GitHub, GitLab (to-dos) and
    /// Gitea can.
    fn can_list_all_notifications(&self) -> bool {
        false
    }

    /// The account's unread notifications in every repository, newest
    /// first, each naming its repository. `last_modified` is the previous
    /// read's [`NotificationPoll::last_modified`]: a host that can tell
    /// answers `notifications: None` when nothing changed since.
    fn all_notifications<'a>(
        &'a self,
        _token: &'a str,
        _last_modified: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no notifications."))) })
    }

    /// Whether the host keeps which notifications are read. Bitbucket and
    /// Azure DevOps have no notifications: Bonsai makes them from pull
    /// requests, and the app keeps what's read on this Mac, by each one's
    /// id and `updated_at`. Marking one read there asks nothing of the
    /// host.
    fn keeps_read_state(&self) -> bool {
        true
    }

    /// Marks every notification read, or every to-do done. `read_before`
    /// (RFC 3339), where the host can take it, spares ones updated after
    /// it: the newest the person has seen.
    fn mark_all_notifications_read<'a>(
        &'a self,
        _token: &'a str,
        _read_before: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("{name} has no notifications."))) })
    }

    /// Whether an issue can be closed as not planned, rather than done:
    /// GitHub can.
    fn can_close_not_planned(&self) -> bool {
        false
    }

    /// Closes an issue as not planned.
    fn close_not_planned<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't close issues as not planned."
            )))
        })
    }

    /// Whether a repository can be forked into the account from Bonsai:
    /// GitHub, GitLab and Gitea can.
    fn can_fork(&self) -> bool {
        false
    }

    /// Forks a repository into the signed-in account. Some hosts finish
    /// copying it a moment after answering.
    fn fork<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        let name = self.kind().name();
        Box::pin(async move { Err(Error::Rejected(format!("Bonsai can't fork on {name} yet."))) })
    }

    /// Whether pull requests and issues can be put in a milestone from
    /// Bonsai.
    fn can_set_milestone(&self) -> bool {
        false
    }

    /// A repository's open milestones, soonest due first, the first 100.
    fn milestones<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Milestone>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Puts a pull request or issue in the milestone with `id`
    /// ([`Milestone::id`]), or takes it out of its milestone with `None`.
    fn set_milestone<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _kind: ItemKind,
        _number: u64,
        _id: Option<u64>,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} milestones can't be set from Bonsai."
            )))
        })
    }

    /// Whether a pull request can be made a draft, or ready for review,
    /// from Bonsai.
    /// Whether the host can merge a pull request on its own once its checks
    /// pass.
    fn can_auto_merge(&self) -> bool {
        false
    }

    /// Has the host merge a pull request as `options` say once its checks
    /// pass, or, with `None`, stop waiting to. Hosts use what they can of
    /// the options.
    fn set_auto_merge<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _options: Option<&'a MergeOptions>,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} can't merge pull requests once their checks pass."
            )))
        })
    }

    /// Whether the host can bring a pull request's branch up to date with
    /// its base.
    fn can_update_branch(&self) -> bool {
        false
    }

    /// Brings a pull request's branch up to date with its base on the host:
    /// a merge of the base on GitHub and Gitea, a rebase on GitLab.
    fn update_branch<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} pull requests can't be updated from Bonsai."
            )))
        })
    }

    /// What stands between pull request `number` and its merge, as its
    /// host reports it; `None` from a host Bonsai doesn't ask.
    fn merge_readiness<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<Option<crate::MergeReadiness>>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether the host would delete pull request `number`'s branch when
    /// it merges, by its own setting for the pull request or its
    /// repository; `None` when it doesn't say. Delete branch starts from
    /// it.
    fn deletes_branch_on_merge<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether [`Provider::deletes_branch_on_merge`] answers for the
    /// repository, the same for each of its pull requests, so it's asked
    /// once: GitHub's and Gitea's settings are the repository's.
    fn branch_setting_is_repository_wide(&self) -> bool {
        false
    }

    /// Whether a merge that doesn't ask to delete the branch keeps it.
    /// GitHub's repository setting (`delete_branch_on_merge`) deletes it
    /// whatever the merge asks.
    fn keeps_branch_when_asked(&self) -> bool {
        true
    }

    /// Where the fork named `fork`, a pull request's
    /// [`PullRequest::head_fork`], is, on a host where that follows from
    /// its name with nothing to ask (Bitbucket). The others say with
    /// [`Provider::merge_readiness`].
    fn fork_named(&self, _fork: &str) -> Option<crate::ForkHead> {
        None
    }

    /// Whether a base branch on this host may take merges through a
    /// merge queue (GitHub) or merge train (GitLab), which
    /// [`Provider::merge_readiness`] then reports: until it has, a plain
    /// merge may be one the host refuses.
    fn has_merge_queues(&self) -> bool {
        false
    }

    /// Adds pull request `number` to its base branch's merge queue, for
    /// `expected_head` when it's given.
    fn enqueue_pull_request<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _expected_head: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} pull requests can't be added to a merge queue from Bonsai."
            )))
        })
    }

    /// Takes pull request `number` out of its base branch's merge queue.
    fn dequeue_pull_request<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} pull requests can't be taken out of a merge queue from Bonsai."
            )))
        })
    }

    fn can_set_draft(&self) -> bool {
        false
    }

    /// Makes a pull request a draft, or marks it ready for review. Returns
    /// its new title when the host marks drafts in the title.
    fn set_draft<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _draft: bool,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "{name} pull requests can't be made drafts from Bonsai."
            )))
        })
    }

    /// Adds a comment to a pull request's or issue's conversation.
    fn add_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        body: &'a str,
    ) -> BoxFuture<'a, Result<Comment>>;

    /// Closes (declines) or reopens a pull request or issue.
    fn set_open<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        open: bool,
    ) -> BoxFuture<'a, Result<()>>;

    /// Changes a pull request's or issue's title, description, labels or a
    /// pull request's base branch.
    fn edit_item<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        edit: &'a ItemEdit,
    ) -> BoxFuture<'a, Result<()>>;

    /// The labels a repository offers, the first 100.
    fn repo_labels<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Label>>>;

    /// Whether a label can be added to the repository from Bonsai: GitHub,
    /// GitLab and Gitea can.
    fn can_create_labels(&self) -> bool {
        false
    }

    /// Adds a label to the repository. `color` is six hex digits.
    fn create_label<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _name: &'a str,
        _color: &'a str,
    ) -> BoxFuture<'a, Result<Label>> {
        let name = self.kind().name();
        Box::pin(async move {
            Err(Error::Rejected(format!(
                "Bonsai can't add labels on {name}."
            )))
        })
    }

    /// The ref a pull request's head can be fetched from, for one from a
    /// fork, such as `pull/7/head`. `None` when the provider has none.
    fn pull_request_ref(&self, number: u64) -> Option<String>;
}

/// What [`PullRequest::head_fork`] holds for a fork the host no longer
/// names: one that was deleted, or that the account can't see. The pull
/// request is still from a fork, and its branch is no branch of the
/// repository it merges into, whatever that repository's branches are
/// called.
pub const UNKNOWN_FORK: &str = "unknown repository";

/// The fork a pull request's head is in when the host gives its head as
/// `owner:branch` and no repository: the owner, when there is one.
pub(crate) fn fork_from_label(label: Option<&str>) -> String {
    label
        .and_then(|label| label.split_once(':'))
        .map(|(owner, _)| owner)
        .filter(|owner| !owner.is_empty())
        .unwrap_or(UNKNOWN_FORK)
        .to_owned()
}

/// A comment's id as [`Comment::id`] holds it: empty for 0, which a host
/// never uses.
pub(crate) fn comment_id(id: u64) -> String {
    if id == 0 {
        String::new()
    } else {
        id.to_string()
    }
}

/// One review from a host's list of a pull request's reviews.
pub(crate) struct ReviewEntry {
    pub reviewer: Reviewer,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub state: ReviewState,
    pub id: Option<String>,
}

/// Folds a pull request's reviews, oldest first, into where each
/// reviewer stands, in the order they first reviewed: a later approval,
/// change request, dismissal or request replaces what came before, and a
/// comment counts only where there's no verdict.
pub(crate) fn fold_reviews(reviews: impl IntoIterator<Item = ReviewEntry>) -> Vec<ReviewerStatus> {
    let mut standing: Vec<ReviewerStatus> = Vec::new();
    for review in reviews {
        let at = standing
            .iter()
            .position(|s| s.reviewer.same_as(&review.reviewer));
        let status = ReviewerStatus {
            reviewer: review.reviewer,
            display_name: review.display_name,
            avatar_url: review.avatar_url,
            state: review.state,
            review_id: review.id,
        };
        match at {
            None => standing.push(status),
            Some(at) => {
                let kept = &mut standing[at];
                let replaces =
                    status.state != ReviewState::Commented || kept.state == ReviewState::Requested;
                if replaces {
                    let display_name = status.display_name.or(kept.display_name.take());
                    let avatar_url = status.avatar_url.or(kept.avatar_url.take());
                    *kept = ReviewerStatus {
                        display_name,
                        avatar_url,
                        ..status
                    };
                }
            }
        }
    }
    standing
}

#[cfg(test)]
mod review_tests {
    use super::{ReviewEntry, ReviewState, Reviewer, fold_reviews};

    fn entry(who: &str, state: ReviewState, id: &str) -> ReviewEntry {
        ReviewEntry {
            reviewer: Reviewer::Person(who.to_owned()),
            display_name: None,
            avatar_url: None,
            state,
            id: Some(id.to_owned()),
        }
    }

    #[test]
    fn a_comment_after_a_verdict_keeps_the_verdict() {
        let states = fold_reviews([
            entry("grace", ReviewState::Commented, "1"),
            entry("linus", ReviewState::ChangesRequested, "2"),
            entry("grace", ReviewState::Approved, "3"),
            entry("grace", ReviewState::Commented, "4"),
            entry("Linus", ReviewState::Dismissed, "5"),
        ]);
        let got: Vec<_> = states
            .iter()
            .map(|s| (s.reviewer.key(), s.state, s.review_id.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("grace", ReviewState::Approved, Some("3")),
                ("Linus", ReviewState::Dismissed, Some("5")),
            ]
        );
    }
}
