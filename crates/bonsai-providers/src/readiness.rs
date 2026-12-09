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
}

impl MergeReadiness {
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        !self.blockers.is_empty()
    }
}

/// A base branch's merge queue, as one pull request sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeQueue {
    /// Where the pull request is in the queue, as the host numbers it,
    /// while it is in it.
    pub position: Option<u32>,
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
