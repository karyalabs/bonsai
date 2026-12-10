//! Why a GitHub pull request can't be merged yet: its GraphQL merge state,
//! review decision, required checks and merge queue, with the base
//! branch's rules for how many approvals it needs.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::json;

use super::GitHub;
use crate::{
    Bypass, Error, ForkHead, HttpClient, ItemState, MergeBlocker, MergeQueue, MergeReadiness,
    QueueEntryState, Request, Result, percent_encode,
};

/// One query for everything GitHub knows about the merge. Branch rules
/// that non-admins may read come from `refUpdateRule`; which checks are
/// required from each check's `isRequired`.
/// The review threads after the first hundred, a hundred at a time.
const MORE_THREADS: &str = "query($owner: String!, $name: String!, $number: Int!, $after: String) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { isResolved } } } } }";
/// How many more pages of review threads are read to count the
/// unresolved ones: past these the count isn't known.
const MORE_THREAD_PAGES: usize = 50;

const QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { viewerPermission pullRequest(number: $number) { state isDraft viewerCanMergeAsAdmin isCrossRepository maintainerCanModify headRepository { url sshUrl owner { login } } mergeable mergeStateStatus reviewDecision isMergeQueueEnabled isInMergeQueue mergeQueueEntry { position state estimatedTimeToMerge } baseRefName baseRef { refUpdateRule { requiredApprovingReviewCount requiredStatusCheckContexts requiresConversationResolution } } reviewRequests(first: 20) { nodes { requestedReviewer { __typename ... on User { login } ... on Bot { login } ... on Mannequin { login } ... on Team { slug } } } } latestOpinionatedReviews(first: 50) { nodes { state author { login } } } reviewThreads(first: 100) { pageInfo { hasNextPage endCursor } nodes { isResolved } } commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes { __typename ... on CheckRun { name status conclusion isRequired(pullRequestNumber: $number) } ... on StatusContext { context state isRequired(pullRequestNumber: $number) } } } } } } } } } }";

/// The first entry of the queue a queued pull request is in, which
/// tells how the queue numbers its places. Asked for by itself, and only
/// of a pull request that has a place: a GitHub Enterprise Server that
/// hasn't the field, or fails on it, then can't fail the read of
/// everything else about the merge, as it could while this was part of
/// [`QUERY`].
const QUEUE_FIRST: &str = "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { mergeQueueEntry { mergeQueue { entries(first: 1) { nodes { position } } } } } } }";

impl<C: HttpClient> GitHub<C> {
    pub(super) async fn readiness(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<MergeReadiness>> {
        let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
        let data: Data = self
            .graphql(
                token,
                QUERY,
                json!({ "owner": owner, "name": name, "number": number }),
            )
            .await?;
        let repository = data.repository.ok_or(Error::NotFound)?;
        // Without write access GitHub reports every pull request blocked.
        let can_write = !matches!(
            repository.viewer_permission.as_deref(),
            Some("READ" | "TRIAGE")
        );
        let mut pull = repository.pull_request.ok_or(Error::NotFound)?;
        // Rulesets aren't in `refUpdateRule`; a host without them, or a
        // token that can't read them, leaves the classic rules alone. A
        // host that couldn't be reached hasn't said there are none: the
        // read fails, to be made again.
        let rules = match self
            .branch_rules(token, full_name, &pull.base_ref_name)
            .await
        {
            Ok(rules) => rules,
            Err(error) if error.is_no_answer() => return Err(error),
            Err(_) => Vec::new(),
        };
        // GitHub answers with a hundred threads at once, and counts no
        // unresolved ones itself: where they hold the merge back, the
        // rest are read too, so one past the first hundred still counts.
        if requires_resolution(&pull, &rules) {
            self.more_threads(token, owner, name, number, &mut pull)
                .await?;
        }
        // A place of 0 already says the queue counts from 0.
        if let Some(entry) = pull.merge_queue_entry.as_mut()
            && entry.position > 0
        {
            entry.first = self.queue_first(token, owner, name, number).await;
        }
        Ok(Some(readiness(pull, &rules, can_write)))
    }

    /// The place GitHub gives the first entry of the queue pull request
    /// `number` is in: see [`QUEUE_FIRST`]. `None` whenever it isn't to
    /// be had, whatever the reason: the place then shows as GitHub
    /// numbers it.
    async fn queue_first(&self, token: &str, owner: &str, name: &str, number: u64) -> Option<u32> {
        let found: serde_json::Value = self
            .graphql(
                token,
                QUEUE_FIRST,
                json!({ "owner": owner, "name": name, "number": number }),
            )
            .await
            .ok()?;
        found["repository"]["pullRequest"]["mergeQueueEntry"]["mergeQueue"]["entries"]["nodes"][0]
            ["position"]
            .as_u64()
            .and_then(|position| u32::try_from(position).ok())
    }

    /// Reads the review threads after the ones `pull` came with into it,
    /// as far as GitHub lists them.
    async fn more_threads(
        &self,
        token: &str,
        owner: &str,
        name: &str,
        number: u64,
        pull: &mut Pull,
    ) -> Result<()> {
        let Some(threads) = pull.review_threads.as_mut() else {
            return Ok(());
        };
        for _ in 0..MORE_THREAD_PAGES {
            // More with nowhere said to read on from can't be read: the
            // threads then stand as not all read.
            let Some(after) = threads.next_page() else {
                return Ok(());
            };
            let data: MoreData = self
                .graphql(
                    token,
                    MORE_THREADS,
                    json!({ "owner": owner, "name": name, "number": number, "after": after }),
                )
                .await?;
            let page = data
                .repository
                .and_then(|r| r.pull_request)
                .and_then(|p| p.review_threads)
                .ok_or(Error::NotFound)?;
            threads.nodes.extend(page.nodes);
            threads.page_info = page.page_info;
        }
        Ok(())
    }

    /// The rules from rulesets that apply to `branch`.
    async fn branch_rules(&self, token: &str, full_name: &str, branch: &str) -> Result<Vec<Rule>> {
        let branch = branch
            .split('/')
            .map(percent_encode)
            .collect::<Vec<_>>()
            .join("/");
        let url = format!(
            "{}/rules/branches/{branch}?per_page=100",
            self.repo_url(full_name)?
        );
        let response = self.send(Request::get(url), Some(token)).await?;
        self.parse(&response.body)
    }

    /// A pull request's GraphQL id, which its mutations name it by.
    async fn pull_request_id(&self, token: &str, full_name: &str, number: u64) -> Result<String> {
        let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
        let found: serde_json::Value = self
            .graphql(
                token,
                "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { id } } }",
                json!({ "owner": owner, "name": name, "number": number }),
            )
            .await?;
        found["repository"]["pullRequest"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(Error::NotFound)
    }

    pub(super) async fn dequeue(&self, token: &str, full_name: &str, number: u64) -> Result<()> {
        let id = self.pull_request_id(token, full_name, number).await?;
        let _: serde_json::Value = self
            .graphql(
                token,
                "mutation($id: ID!) { dequeuePullRequest(input: {id: $id}) { mergeQueueEntry { position } } }",
                json!({ "id": id }),
            )
            .await?;
        Ok(())
    }

    pub(super) async fn enqueue(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        expected_head: Option<&str>,
    ) -> Result<()> {
        let id = self.pull_request_id(token, full_name, number).await?;
        let _: serde_json::Value = self
            .graphql(
                token,
                "mutation($id: ID!, $head: GitObjectID) { enqueuePullRequest(input: {pullRequestId: $id, expectedHeadOid: $head}) { mergeQueueEntry { position } } }",
                json!({ "id": id, "head": expected_head }),
            )
            .await?;
        Ok(())
    }
}

/// Puts GitHub's answers together into blockers, in the order a person
/// would deal with them.
/// Whether the base branch's rules hold a merge back until every review
/// thread is resolved.
fn requires_resolution(pull: &Pull, rules: &[Rule]) -> bool {
    pull.base_ref
        .as_ref()
        .and_then(|r| r.ref_update_rule.as_ref())
        .is_some_and(|r| r.requires_conversation_resolution)
        || rules.iter().any(|r| {
            r.parameters
                .as_ref()
                .is_some_and(|p| p.thread_resolution == Some(true))
        })
}

fn readiness(pull: Pull, rules: &[Rule], can_write: bool) -> MergeReadiness {
    let mut blockers = Vec::new();
    let resolve = requires_resolution(&pull, rules);
    // A fork that was deleted has no repository left to fetch from.
    let fork = pull
        .head_repository
        .filter(|_| pull.is_cross_repository == Some(true))
        .map(|repo| ForkHead {
            owner: repo.owner.login,
            https_url: format!("{}.git", repo.url.trim_end_matches('/')),
            ssh_url: repo.ssh_url,
            maintainers_can_push: pull.maintainer_can_modify,
        });
    let classic = pull.base_ref.and_then(|r| r.ref_update_rule);
    if pull.is_draft {
        blockers.push(MergeBlocker::Draft);
    }
    let state = pull.merge_state_status.as_deref().unwrap_or("UNKNOWN");
    if pull.mergeable.as_deref() == Some("CONFLICTING") || state == "DIRTY" {
        blockers.push(MergeBlocker::Conflicts);
    }
    if state == "BEHIND" {
        blockers.push(MergeBlocker::Behind);
    }

    // Required checks: the ones GitHub marks required on this pull
    // request, and those the rules name that haven't reported at all.
    let mut required: BTreeSet<String> = classic
        .as_ref()
        .map(|r| r.required_status_check_contexts.iter().flatten().cloned())
        .into_iter()
        .flatten()
        .collect();
    for rule in rules {
        if let Some(checks) = rule
            .parameters
            .as_ref()
            .and_then(|p| p.status_checks.as_ref())
        {
            required.extend(checks.iter().map(|c| c.context.clone()));
        }
    }
    let contexts = pull
        .commits
        .nodes
        .into_iter()
        .flatten()
        .filter_map(|c| c.commit.status_check_rollup)
        .flat_map(|r| r.contexts.nodes.into_iter().flatten());
    let (mut failing, mut pending) = (Vec::new(), Vec::new());
    let mut reported = BTreeSet::new();
    for context in contexts {
        let Some(name) = context.name.or(context.context) else {
            continue;
        };
        reported.insert(name.clone());
        if !context.is_required {
            continue;
        }
        let failed = match (&context.state, &context.status) {
            (Some(state), _) => match state.as_str() {
                "ERROR" | "FAILURE" => Some(true),
                "PENDING" | "EXPECTED" => Some(false),
                _ => None,
            },
            (None, Some(status)) if status != "COMPLETED" => Some(false),
            (None, _) => match context.conclusion.as_deref() {
                Some(
                    "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
                    | "STALE",
                ) => Some(true),
                _ => None,
            },
        };
        match failed {
            Some(true) => failing.push(name),
            Some(false) => pending.push(name),
            None => {}
        }
    }
    pending.extend(required.into_iter().filter(|name| !reported.contains(name)));
    for names in [&mut failing, &mut pending] {
        names.sort();
        names.dedup();
    }
    if !failing.is_empty() {
        blockers.push(MergeBlocker::ChecksFailing(failing));
    }
    if !pending.is_empty() {
        blockers.push(MergeBlocker::ChecksPending(pending));
    }

    let reviews = pull
        .latest_opinionated_reviews
        .map_or_default(|r| r.nodes.into_iter().flatten().collect::<Vec<_>>());
    let by = |state: &str| -> Vec<String> {
        reviews
            .iter()
            .filter(|r| r.state == state)
            .filter_map(|r| r.author.as_ref().map(|a| a.login.clone()))
            .collect()
    };
    match pull.review_decision.as_deref() {
        Some("CHANGES_REQUESTED") => {
            blockers.push(MergeBlocker::ChangesRequested(by("CHANGES_REQUESTED")));
        }
        Some("REVIEW_REQUIRED") => {
            let needed = rules
                .iter()
                .filter_map(|r| r.parameters.as_ref()?.approving_review_count)
                .chain(
                    classic
                        .as_ref()
                        .and_then(|r| r.required_approving_review_count),
                )
                .max()
                .filter(|n| *n > 0);
            let requested = pull
                .review_requests
                .map_or_default(|r| r.nodes.into_iter().flatten().collect::<Vec<_>>())
                .into_iter()
                .filter_map(|r| r.requested_reviewer)
                .filter_map(|r| r.login.or(r.slug))
                .collect();
            blockers.push(MergeBlocker::Approvals {
                approved: u32::try_from(by("APPROVED").len()).unwrap_or(u32::MAX),
                required: needed,
                requested,
            });
        }
        _ => {}
    }

    // Threads GitHub has that weren't read may be unresolved too: the
    // count is then of some of them, and isn't given. Whether there are
    // more is GitHub's `hasNextPage` alone: more with no cursor to read
    // them from are as unread as those past the last page asked for.
    let all_read = pull
        .review_threads
        .as_ref()
        .is_none_or(|threads| !threads.has_more());
    let unresolved = pull.review_threads.map_or_default(|t| {
        t.nodes
            .into_iter()
            .flatten()
            .filter(|t| !t.is_resolved)
            .count()
    });
    // Where not all were read, the rule holds the merge back for all
    // that is known, also when every thread read is resolved: saying
    // nothing would hide the one unresolved thread after them.
    if resolve && (unresolved > 0 || !all_read) {
        blockers.push(MergeBlocker::UnresolvedConversations(
            u32::try_from(unresolved).ok().filter(|_| all_read),
        ));
    }

    if blockers.is_empty() {
        match state {
            // Blocked by a rule Bonsai doesn't name. A merge queue holds
            // pull requests back from merging on their own.
            "BLOCKED" if !can_write => blockers.push(MergeBlocker::Other(
                "You need write access to this repository to merge it.".to_owned(),
            )),
            "BLOCKED" if !pull.is_merge_queue_enabled => blockers.push(MergeBlocker::Other(
                format!("A rule on {} blocks merging.", pull.base_ref_name),
            )),
            "UNKNOWN" => blockers.push(MergeBlocker::Checking),
            _ => {}
        }
    }
    // An entry is the queue's own word that it is queued, should the
    // flag lag behind it.
    let queued = pull.is_in_merge_queue || pull.merge_queue_entry.is_some();
    let entry = pull.merge_queue_entry;
    let merge_queue = pull.is_merge_queue_enabled.then(|| MergeQueue {
        queued,
        position: entry.as_ref().map(QueueEntry::place),
        entry: entry.as_ref().and_then(|e| match e.state.as_deref()? {
            "QUEUED" => Some(QueueEntryState::Waiting),
            "AWAITING_CHECKS" => Some(QueueEntryState::AwaitingChecks),
            "MERGEABLE" => Some(QueueEntryState::Mergeable),
            "UNMERGEABLE" => Some(QueueEntryState::Unmergeable),
            "LOCKED" => Some(QueueEntryState::Locked),
            _ => None,
        }),
        // An estimate below zero is one that's overdue: none to go.
        estimated_seconds: entry
            .as_ref()
            .and_then(|e| e.estimated_time_to_merge)
            .map(|seconds| u64::try_from(seconds).unwrap_or(0)),
        train: false,
    });
    MergeReadiness {
        blockers,
        merge_queue,
        fork,
        bypass: bypass(state, pull.viewer_can_merge_as_admin),
        state: match pull.state.as_deref() {
            Some("OPEN") => Some(ItemState::Open),
            Some("MERGED") => Some(ItemState::Merged),
            Some("CLOSED") => Some(ItemState::Closed),
            _ => None,
        },
    }
}

/// Whether GitHub lets this viewer merge whatever the rules Bonsai read
/// say: its merge state is worked out for the viewer, so a clean one means
/// the rules don't bind them; and admins, or bypass actors, may merge past
/// them.
fn bypass(state: &str, as_admin: bool) -> Option<Bypass> {
    match state {
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" => Some(Bypass::HostAllows),
        _ if as_admin => Some(Bypass::Admin),
        _ => None,
    }
}

#[derive(Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    viewer_permission: Option<String>,
    pull_request: Option<Pull>,
}

/// GitHub's answer, field for field: its flags are its own.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    /// `OPEN`, `CLOSED` or `MERGED`.
    state: Option<String>,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    viewer_can_merge_as_admin: bool,
    is_cross_repository: Option<bool>,
    maintainer_can_modify: Option<bool>,
    head_repository: Option<HeadRepository>,
    mergeable: Option<String>,
    merge_state_status: Option<String>,
    review_decision: Option<String>,
    #[serde(default)]
    is_merge_queue_enabled: bool,
    #[serde(default)]
    is_in_merge_queue: bool,
    merge_queue_entry: Option<QueueEntry>,
    base_ref_name: String,
    base_ref: Option<BaseRef>,
    review_requests: Option<Nodes<ReviewRequest>>,
    latest_opinionated_reviews: Option<Nodes<Review>>,
    review_threads: Option<Threads>,
    commits: Nodes<CommitNode>,
}

/// A page of a pull request's review threads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Threads {
    page_info: Option<PageInfo>,
    #[serde(default = "Vec::new")]
    nodes: Vec<Option<Thread>>,
}

impl Threads {
    /// Whether GitHub has threads after these.
    fn has_more(&self) -> bool {
        self.page_info
            .as_ref()
            .is_some_and(|info| info.has_next_page)
    }

    /// Where the threads after these start, when GitHub has more and
    /// says where.
    fn next_page(&self) -> Option<&str> {
        self.page_info
            .as_ref()
            .filter(|info| info.has_next_page)?
            .end_cursor
            .as_deref()
            .filter(|cursor| !cursor.is_empty())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    #[serde(default)]
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// What [`MORE_THREADS`] answers.
#[derive(Deserialize)]
struct MoreData {
    repository: Option<MoreRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoreRepository {
    pull_request: Option<MorePull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MorePull {
    review_threads: Option<Threads>,
}

/// The repository a pull request's branch is in.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadRepository {
    /// Its web address, which with `.git` is its HTTPS clone URL.
    url: String,
    ssh_url: Option<String>,
    owner: Owner,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

#[derive(Deserialize)]
struct Nodes<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueEntry {
    position: u32,
    state: Option<String>,
    /// Seconds until it merges, as GitHub reckons: an `Int`, which an
    /// overdue one may put below zero.
    estimated_time_to_merge: Option<i64>,
    /// The place of the first entry of the queue it is in, when that
    /// was asked for and answered: see [`QUEUE_FIRST`].
    #[serde(skip)]
    first: Option<u32>,
}

impl QueueEntry {
    /// The entry's place in the queue, the first being 1.
    ///
    /// GitHub's schema says of `position` only "The position of this
    /// entry in the queue", not whether the first is 0 or 1, so the
    /// queue's first entry is asked for and tells: numbered 0 (as this
    /// one is, when it is the first), the places are counted from 0 and
    /// one is added; otherwise, or when the first entry isn't known,
    /// they are as GitHub gives them, and never less than 1.
    fn place(&self) -> u32 {
        if self.position == 0 || self.first == Some(0) {
            self.position.saturating_add(1)
        } else {
            self.position
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BaseRef {
    ref_update_rule: Option<RefUpdateRule>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefUpdateRule {
    required_approving_review_count: Option<u32>,
    #[serde(default)]
    required_status_check_contexts: Option<Vec<String>>,
    #[serde(default)]
    requires_conversation_resolution: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequest {
    requested_reviewer: Option<Reviewer>,
}

/// A user, bot or mannequin has a login; a team has a slug.
#[derive(Deserialize)]
struct Reviewer {
    login: Option<String>,
    slug: Option<String>,
}

#[derive(Deserialize)]
struct Review {
    state: String,
    author: Option<Login>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: Commit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    contexts: Nodes<RollupEntry>,
}

/// A check run (`name`, `status`, `conclusion`) or a commit status
/// (`context`, `state`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollupEntry {
    name: Option<String>,
    status: Option<String>,
    conclusion: Option<String>,
    context: Option<String>,
    state: Option<String>,
    #[serde(default)]
    is_required: bool,
}

/// One rule from `GET /repos/{owner}/{repo}/rules/branches/{branch}`.
#[derive(Deserialize)]
struct Rule {
    parameters: Option<RuleParameters>,
}

#[derive(Deserialize)]
struct RuleParameters {
    /// `pull_request` rules.
    #[serde(rename = "required_approving_review_count")]
    approving_review_count: Option<u32>,
    #[serde(rename = "required_review_thread_resolution")]
    thread_resolution: Option<bool>,
    /// `required_status_checks` rules.
    #[serde(rename = "required_status_checks")]
    status_checks: Option<Vec<RequiredCheck>>,
}

#[derive(Deserialize)]
struct RequiredCheck {
    context: String,
}
