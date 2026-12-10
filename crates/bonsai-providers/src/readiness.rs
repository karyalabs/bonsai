//! What stands between a pull request and its merge, as its host reports
//! it (CONTEXT.md: Merge blocker).

/// Why a pull request can't be merged yet, and how its base branch takes
/// merges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeReadiness {
    /// Empty when the host would merge it now.
    pub blockers: Vec<MergeBlocker>,
    /// The base branch takes merges through a merge queue, so merging adds
    /// the pull request to it.
    pub merge_queue: Option<MergeQueue>,
    /// The fork its branch is in, for resolving its conflicts here:
    /// `None` for a branch in the same repository, or when the host
    /// doesn't say where the fork is.
    pub fork: Option<ForkHead>,
    /// The host lets this viewer merge despite what `blockers` lists,
    /// when it says so. Conflicts and drafts still hold.
    pub bypass: Option<Bypass>,
    /// Where the pull request itself stands, when the answer says: one
    /// that merged or closed since it was listed, as a merge queue
    /// leaves it, is read again.
    pub state: Option<crate::ItemState>,
}

impl MergeReadiness {
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        !self.blockers.is_empty()
    }
}

/// Why the host would merge a pull request whose base branch's rules
/// aren't all met.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bypass {
    /// The viewer is an admin, or a bypass actor, whom the rules don't
    /// bind (GitHub: `viewerCanMergeAsAdmin`).
    Admin,
    /// The host reports it mergeable for this viewer, whatever the rules
    /// Bonsai read say.
    HostAllows,
}

/// The fork a pull request's branch is in, as Git reaches it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForkHead {
    /// Who owns the fork: a user or organization, or on GitLab a group's
    /// path, such as `ada` or `team/web`. On Azure DevOps, where a fork
    /// is a repository of its own in a project, the fork's name.
    pub owner: String,
    /// The fork's HTTPS clone URL.
    pub https_url: String,
    /// The fork's SSH clone URL, when the host has one.
    pub ssh_url: Option<String>,
    /// Whether people who can merge the pull request may push to its
    /// branch (GitHub: allow edits from maintainers; GitLab: allow
    /// commits from members who can merge; Gitea: allow edits from
    /// maintainers). `None` when the host doesn't say.
    pub maintainers_can_push: Option<bool>,
}

/// A base branch's merge queue, as one pull request sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeQueue {
    /// Whether the pull request is in the queue.
    pub queued: bool,
    /// Where it is in the queue, as the host numbers it, when the host
    /// says: GitHub can say a pull request is queued a moment before it
    /// has a place.
    pub position: Option<u32>,
    /// What the queue is doing with it, when the host says.
    pub entry: Option<QueueEntryState>,
    /// How long the host reckons until it merges, in seconds, when it
    /// gives an estimate (GitHub: `estimatedTimeToMerge`).
    pub estimated_seconds: Option<u64>,
    /// The host calls its queue a merge train (GitLab).
    pub train: bool,
}

/// What a merge queue is doing with a pull request in it (GitHub:
/// `MergeQueueEntryState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueEntryState {
    /// Waiting for its turn.
    Waiting,
    /// Its checks, run on it merged with those ahead of it, haven't
    /// finished.
    AwaitingChecks,
    /// Its checks passed: it merges when those ahead of it have.
    Mergeable,
    /// It can't merge as it is: its checks failed or it conflicts with
    /// what is ahead of it. The queue drops it.
    Unmergeable,
    /// It is being merged, and can no longer be taken out.
    Locked,
    /// Not in the queue yet: it joins once its checks pass (GitLab: set
    /// to board the merge train when its pipeline succeeds).
    Scheduled,
}

/// One reason a pull request can't be merged yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeBlocker {
    /// It is still a draft.
    Draft,
    /// Its branch conflicts with its base.
    Conflicts,
    /// Its base requires branches to be up to date before they merge, and
    /// this one is behind.
    Behind,
    /// Required checks failed: their names, or none when the host doesn't
    /// say which.
    ChecksFailing(Vec<String>),
    /// Required checks haven't finished, or haven't started: their names,
    /// or none when the host doesn't say which.
    ChecksPending(Vec<String>),
    /// It needs more approving reviews.
    Approvals {
        /// Approvals it has.
        approved: u32,
        /// Approvals it needs, when the host says.
        required: Option<u32>,
        /// People and teams asked to review who haven't yet.
        requested: Vec<String>,
    },
    /// These reviewers asked for changes, and that holds the merge.
    ChangesRequested(Vec<String>),
    /// Its base requires every conversation resolved: how many aren't,
    /// when the host says.
    UnresolvedConversations(Option<u32>),
    /// The host is still working out whether it can merge.
    Checking,
    /// Anything else the host names, in its own words: a policy, a rule.
    Other(String),
}

/// Whether `name` matches `pattern`, where `*` stands for any run of
/// characters: Gitea's required status checks are such patterns.
pub(crate) fn glob_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(first) = parts.next() else {
        return pattern == name;
    };
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::glob_matches;

    #[test]
    fn matches_globs() {
        assert!(glob_matches("ci/build", "ci/build"));
        assert!(!glob_matches("ci/build", "ci/build2"));
        assert!(glob_matches("ci/*", "ci/build"));
        assert!(glob_matches("*", "anything"));
        assert!(glob_matches("test (*)", "test (linux)"));
        assert!(glob_matches("a*b*c", "a-x-b-y-c"));
        assert!(!glob_matches("a*b*c", "a-x-c"));
        assert!(!glob_matches("ab*ba", "aba"));
    }
}
