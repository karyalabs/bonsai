//! What's been read in inboxes Bonsai makes itself (CONTEXT.md: Inbox):
//! Bitbucket and Azure DevOps have no notifications, so Bonsai makes them
//! from pull requests, and their hosts keep no read state. It's kept on
//! this Mac instead, beside the accounts file, as
//! `{"host/account": {"item id": {"at": updated_at, "read": seconds}}}`:
//! an item reads as unread again once it's updated after it was read.
//!
//! Every change reads the file, changes it and writes it back at once, on
//! the main thread, so the app's windows don't undo each other's.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use bonsai_providers::Notification;
use serde::{Deserialize, Serialize};

/// The most items remembered for one account; the ones read longest ago
/// go first.
const MOST_PER_ACCOUNT: usize = 500;

/// One item, as it was when it was read.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Entry {
    /// The item's `updated_at` then.
    at: String,
    /// When it was read, in seconds since 1970: the ones read longest ago
    /// are forgotten first. Not by `at`: an old pull request that still
    /// waits would be forgotten as soon as it was read.
    #[serde(default)]
    read: u64,
}

#[derive(Debug, Default)]
pub struct InboxReads {
    path: PathBuf,
    read: BTreeMap<String, BTreeMap<String, Entry>>,
}

/// An item's id as it's kept: hosts' repository names don't tell case
/// apart, and a remote's URL may spell one differently than the host.
fn kept_id(notification: &Notification) -> String {
    notification.id.to_lowercase()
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
            .and_then(|items| items.get(&kept_id(notification)))
            .is_some_and(|entry| entry.at.as_str() >= notification.updated_at.as_str())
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
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        self.mark_at(account, notifications, now);
    }

    fn mark_at<'a>(
        &mut self,
        account: &str,
        notifications: impl IntoIterator<Item = &'a Notification>,
        now: u64,
    ) {
        let items = self.read.entry(account.to_owned()).or_default();
        for n in notifications {
            let entry = items.entry(kept_id(n)).or_default();
            if n.updated_at > entry.at {
                entry.at.clone_from(&n.updated_at);
            }
            entry.read = entry.read.max(now);
        }
        if items.len() > MOST_PER_ACCOUNT {
            let mut times: Vec<u64> = items.values().map(|entry| entry.read).collect();
            times.sort_unstable();
            let cut = times[items.len() - MOST_PER_ACCOUNT];
            items.retain(|_, entry| entry.read >= cut);
        }
        self.save();
    }

    /// Writes beside the file and renames over it, so a crash or another
    /// Bonsai reading meanwhile never sees half of it. It names private
    /// repositories, so only this user can read it.
    fn save(&self) {
        let Ok(json) = serde_json::to_vec_pretty(&self.read) else {
            return;
        };
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let temp = self
            .path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let written = (|| -> std::io::Result<()> {
            use std::io::Write as _;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&temp)?;
            file.write_all(&json)?;
            drop(file);
            std::fs::rename(&temp, &self.path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{Notification, NotificationSubject};

    use super::{InboxReads, MOST_PER_ACCOUNT};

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

    #[test]
    fn tells_no_case_apart_in_an_items_repository() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = dir.path().join("accounts.json");
        let mut reads = InboxReads::load(&accounts);
        reads.mark(
            "dev.azure.com/ada",
            [&item("Ada/Engine/engine#7", "2026-11-10T09:00:00Z")],
        );
        let reads = InboxReads::load(&accounts);
        assert!(reads.is_read(
            "dev.azure.com/ada",
            &item("ada/engine/Engine#7", "2026-11-10T09:00:00Z")
        ));
    }

    #[test]
    fn forgets_the_ones_read_longest_ago_not_the_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = dir.path().join("accounts.json");
        let mut reads = InboxReads::load(&accounts);
        let first = item("ada/engine#0", "2026-11-10T09:00:00Z");
        reads.mark_at("a", [&first], 1);
        for n in 1..MOST_PER_ACCOUNT {
            let n = u64::try_from(n).unwrap();
            let read = item(&format!("ada/engine#{n}"), "2026-11-10T09:00:00Z");
            reads.mark_at("a", [&read], 1 + n);
        }
        // An old pull request that still waits, read last: it stays read,
        // and the one read first goes.
        let old = item("ada/engine#9000", "2020-01-01T00:00:00Z");
        reads.mark_at("a", [&old], 10_000);
        let reads = InboxReads::load(&accounts);
        assert!(reads.is_read("a", &old));
        assert!(!reads.is_read("a", &first));
        assert_eq!(reads.read["a"].len(), MOST_PER_ACCOUNT);
    }

    #[test]
    fn starts_over_from_a_file_it_cannot_read_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = dir.path().join("accounts.json");
        std::fs::write(InboxReads::path(&accounts), b"{\"a\": [1, 2").unwrap();
        let mut reads = InboxReads::load(&accounts);
        let read = item("ada/engine#7", "2026-11-10T09:00:00Z");
        assert!(!reads.is_read("a", &read));
        reads.mark("a", [&read]);
        assert!(InboxReads::load(&accounts).is_read("a", &read));
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["inbox-read.json".to_owned()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(InboxReads::path(&accounts))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
