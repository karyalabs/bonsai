//! An inbox made from pull requests, for hosts with no notifications API
//! (Bitbucket Cloud and Azure DevOps): the open ones that ask the account
//! for a review it hasn't given, and the account's own ones that someone
//! else commented on, approved or asked changes of, or whose build failed.
//!
//! These hosts keep no read state, so the app keeps it (by each item's id
//! and `updated_at`): an item's `updated_at` is the newest thing someone
//! else did, so it reads as unread again only when there's news.

use crate::{Error, Notification, NotificationSubject, PullRequest};

/// The fewest seconds between two reads of the whole inbox: each read
/// asks several lists, so it goes slower than one notifications request.
pub(crate) const POLL_SECONDS: u64 = 300;
/// The most of the account's own pull requests looked into further (their
/// comments, votes or builds), most recently updated first.
pub(crate) const MOST_AUTHORED: usize = 5;

/// Whether a request that failed says something about only the place it
/// asked of (a repository or project the account can't read, or that has
/// no pull requests), so the rest of the inbox still shows. Anything else
/// (the network, the sign-in, a rate limit, the host's own trouble) fails
/// the whole read: what's listed stays as it was and the read backs off,
/// rather than items leaving the list and coming back as if new.
pub(crate) fn only_there(error: &Error) -> bool {
    match error {
        Error::Network { .. } | Error::Unauthorized(_) | Error::RateLimited(..) => false,
        Error::Status { status, .. } => (400..500).contains(status) && *status != 408,
        _ => true,
    }
}

/// Why one of the account's own pull requests is in the inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Comment,
    Approved,
    ChangesRequested,
    CiFailed,
}

impl Why {
    fn reason(self) -> &'static str {
        match self {
            Self::Comment => "New comment",
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::CiFailed => "CI failed",
        }
    }
}

/// Something someone else did on one of the account's pull requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    /// RFC 3339.
    pub at: String,
    pub why: Why,
}

/// What the inbox calls a pull request by: one item each, so marking it
/// read holds until there's news.
pub(crate) fn item_id(repository: &str, number: u64) -> String {
    format!("{repository}#{number}")
}

/// A time as `YYYY-MM-DDTHH:MM:SSZ` when it is in UTC, the way GitHub
/// writes them, so times from different fields and hosts sort as text.
pub(crate) fn utc(time: &str) -> String {
    let utc = time.ends_with('Z') || time.ends_with("+00:00");
    match time.get(..19) {
        Some(head) if utc && time.len() >= 20 => format!("{head}Z"),
        _ => time.to_owned(),
    }
}

/// A pull request that waits for the account's review, as of `at`: when
/// it opened or someone else last did something on it.
pub(crate) fn review_request(
    repository: &str,
    repository_url: &str,
    pull: &PullRequest,
    at: &str,
) -> Notification {
    notification(repository, repository_url, pull, "Review requested", at)
}

/// One of the account's own pull requests, when someone else did
/// something on it: the newest thing is the reason.
pub(crate) fn activity(
    repository: &str,
    repository_url: &str,
    pull: &PullRequest,
    events: &[Event],
) -> Option<Notification> {
    let newest = events.iter().max_by(|a, b| utc(&a.at).cmp(&utc(&b.at)))?;
    Some(notification(
        repository,
        repository_url,
        pull,
        newest.why.reason(),
        &newest.at,
    ))
}

fn notification(
    repository: &str,
    repository_url: &str,
    pull: &PullRequest,
    reason: &str,
    at: &str,
) -> Notification {
    Notification {
        id: item_id(repository, pull.number),
        title: pull.title.clone(),
        subject: NotificationSubject::PullRequest,
        number: Some(pull.number),
        reason: reason.to_owned(),
        web_url: Some(pull.web_url.clone()).filter(|u| !u.is_empty()),
        updated_at: utc(at),
        repository: Some(repository.to_owned()),
        repository_url: Some(repository_url.to_owned()),
    }
}

/// The newest first, one item per pull request.
pub(crate) fn finish(mut list: Vec<Notification>) -> Vec<Notification> {
    list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let mut seen = std::collections::HashSet::new();
    list.retain(|n| seen.insert(n.id.clone()));
    list.truncate(50);
    list
}

#[cfg(test)]
mod tests {
    use super::{only_there, utc};
    use crate::Error;

    #[test]
    fn fails_the_whole_read_for_trouble_that_is_not_one_places() {
        let status = |status| Error::Status {
            host: "h".into(),
            status,
        };
        assert!(only_there(&Error::NotFound));
        assert!(only_there(&status(403)));
        assert!(!only_there(&status(503)));
        assert!(!only_there(&Error::RateLimited("h".into(), None)));
        assert!(!only_there(&Error::Network {
            host: "h".into(),
            message: "down".into()
        }));
    }

    #[test]
    fn writes_times_in_utc() {
        assert_eq!(
            utc("2026-11-14T08:30:00.123456+00:00"),
            "2026-11-14T08:30:00Z"
        );
        assert_eq!(utc("2026-11-14T08:30:00.1234567Z"), "2026-11-14T08:30:00Z");
        assert_eq!(utc("2026-11-14T08:30:00Z"), "2026-11-14T08:30:00Z");
        assert_eq!(
            utc("2026-11-14T08:30:00+02:00"),
            "2026-11-14T08:30:00+02:00"
        );
    }
}
