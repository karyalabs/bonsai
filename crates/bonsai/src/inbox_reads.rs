//! What's been read in inboxes Bonsai makes itself (CONTEXT.md: Inbox):
//! Bitbucket and Azure DevOps have no notifications, so Bonsai makes them
//! from pull requests, and their hosts keep no read state. It's kept on
//! this Mac instead, beside the accounts file, as
//! `{"host/account": {"item id": "updated_at"}}`: an item reads as unread
//! again once it's updated after it was read.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use bonsai_providers::Notification;

/// The most items remembered for one account; the ones read longest ago
/// go first.
const MOST_PER_ACCOUNT: usize = 500;

#[derive(Debug, Default)]
pub struct InboxReads {
    path: PathBuf,
    read: BTreeMap<String, BTreeMap<String, String>>,
}

impl InboxReads {
    /// The file beside `accounts_path`.
    #[must_use]
    pub fn path(accounts_path: &Path) -> PathBuf {
        accounts_path.with_file_name("inbox-read.json")
    }

    /// Reads the file beside `accounts_path`; nothing read when it's
    /// missing or unreadable.
    #[must_use]
    pub fn load(accounts_path: &Path) -> Self {
        let path = Self::path(accounts_path);
        let read = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, read }
    }

    /// Whether `account` read `notification` as it is now.
    #[must_use]
    pub fn is_read(&self, account: &str, notification: &Notification) -> bool {
        self.read
            .get(account)
            .and_then(|items| items.get(&notification.id))
            .is_some_and(|at| at.as_str() >= notification.updated_at.as_str())
    }

    /// `list` without what `account` read.
    #[must_use]
    pub fn unread(&self, account: &str, mut list: Vec<Notification>) -> Vec<Notification> {
        list.retain(|n| !self.is_read(account, n));
        list
    }

    /// Records `notifications` read by `account`, and saves.
    pub fn mark<'a>(
        &mut self,
        account: &str,
        notifications: impl IntoIterator<Item = &'a Notification>,
    ) {
        let items = self.read.entry(account.to_owned()).or_default();
        for n in notifications {
            let at = items.entry(n.id.clone()).or_default();
            if n.updated_at > *at {
                at.clone_from(&n.updated_at);
            }
        }
        if items.len() > MOST_PER_ACCOUNT {
            let mut times: Vec<String> = items.values().cloned().collect();
            times.sort();
            let cut = times[items.len() - MOST_PER_ACCOUNT].clone();
            items.retain(|_, at| *at >= cut);
        }
        self.save();
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.read) {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&self.path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{Notification, NotificationSubject};

    use super::InboxReads;

    fn item(id: &str, at: &str) -> Notification {
        Notification {
            id: id.into(),
            title: "Tabs".into(),
            subject: NotificationSubject::PullRequest,
            number: Some(7),
            reason: "Review requested".into(),
            web_url: None,
            updated_at: at.into(),
            repository: Some("ada/engine".into()),
            repository_url: None,
        }
    }

    #[test]
    fn keeps_what_was_read_until_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = dir.path().join("accounts.json");
        let mut reads = InboxReads::load(&accounts);
        let old = item("ada/engine#7", "2026-11-10T09:00:00Z");
        reads.mark("bitbucket.org/ada", [&old]);

        let reads = InboxReads::load(&accounts);
        assert!(reads.is_read("bitbucket.org/ada", &old));
        assert!(!reads.is_read("bitbucket.org/grace", &old));
        let newer = item("ada/engine#7", "2026-11-11T09:00:00Z");
        let other = item("ada/engine#8", "2026-11-09T09:00:00Z");
        let unread = reads.unread("bitbucket.org/ada", vec![old, newer.clone(), other.clone()]);
        assert_eq!(unread, vec![newer, other]);
    }
}
