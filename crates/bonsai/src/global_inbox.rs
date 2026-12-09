//! The Inbox across every connected account (CONTEXT.md: Inbox): each
//! account's unread notifications in every repository, read in the
//! background at the pace its host asks for, counted on the Dock icon,
//! with a system notification for a new review request or mention while
//! Bonsai is in the background.
//!
//! The timing is plain data ([`Schedule`], [`Activity`]) driven by a clock
//! the app passes in, so tests step through it without waiting.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use bonsai_providers::{Error as ProviderError, Notification, NotificationPoll, ProviderKind};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Global, SharedString, SystemNotification, Task,
};

use crate::{
    accounts::{Accounts, Connected, account_provider},
    hosted::HostedEnv,
    inbox_reads::InboxReads,
    remote_browser::repository_key,
};

/// The least time between two reads of one account's inbox, whatever the
/// host allows.
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);
/// The longest wait after failed reads, such as while offline.
pub const MAX_BACKOFF: Duration = Duration::from_mins(15);
/// How long Bonsai may stay in the background before it stops reading.
pub const IDLE_PAUSE: Duration = Duration::from_mins(30);
/// The longest an account's inbox goes without being read whole. GitHub
/// answers 304 Not Modified until a new notification arrives, so one read
/// on its website would stay listed, and counted on the Dock icon, for as
/// long as the validator is sent.
pub const FULL_READ_EVERY: Duration = Duration::from_mins(10);
/// How often the poller looks at what's due.
const TICK: Duration = Duration::from_secs(15);

/// The time now; tests pass one they move by hand.
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// When one account's inbox is read next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// Between successful reads: the host's poll interval, at least
    /// [`MIN_INTERVAL`].
    interval: Duration,
    /// `None` reads at the next look.
    next: Option<Instant>,
    /// Failed reads in a row.
    failures: u32,
    /// The host's validator from the last read, sent back so an unchanged
    /// inbox costs nothing.
    last_modified: Option<String>,
    /// When the whole list was last read, rather than "nothing changed".
    full_read: Option<Instant>,
    /// Until when the host said not to ask, as it limited requests: not
    /// even as Bonsai comes back to the front, only on Refresh.
    held_until: Option<Instant>,
    running: bool,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            interval: MIN_INTERVAL,
            next: None,
            failures: 0,
            last_modified: None,
            full_read: None,
            held_until: None,
            running: false,
        }
    }
}

impl Schedule {
    #[must_use]
    pub fn is_due(&self, now: Instant) -> bool {
        !self.running
            && self.next.is_none_or(|next| now >= next)
            && self.held_until.is_none_or(|until| now >= until)
    }

    /// Whether the host said not to ask before a time still to come.
    #[must_use]
    pub fn is_held(&self, now: Instant) -> bool {
        self.held_until.is_some_and(|until| now < until)
    }

    #[must_use]
    pub fn interval(&self) -> Duration {
        self.interval
    }

    #[must_use]
    pub fn next(&self) -> Option<Instant> {
        self.next
    }

    #[must_use]
    pub fn last_modified(&self) -> Option<&str> {
        self.last_modified.as_deref()
    }

    /// The validator to send with a read at `now`: none once the whole
    /// list hasn't been read for [`FULL_READ_EVERY`], so what was read
    /// elsewhere leaves the list.
    #[must_use]
    pub fn validator(&self, now: Instant) -> Option<&str> {
        let fresh = self
            .full_read
            .is_some_and(|at| now.saturating_duration_since(at) < FULL_READ_EVERY);
        self.last_modified.as_deref().filter(|_| fresh)
    }

    /// Reads the whole list next time, whatever the host says changed.
    pub fn forget_validator(&mut self) {
        self.last_modified = None;
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn start(&mut self) {
        self.running = true;
    }

    /// A read that worked, with what the host said about the next one.
    pub fn succeed(&mut self, now: Instant, poll: &NotificationPoll) {
        self.running = false;
        self.failures = 0;
        self.held_until = None;
        self.interval = poll
            .poll_interval
            .map_or(MIN_INTERVAL, Duration::from_secs)
            .max(MIN_INTERVAL);
        if poll.last_modified.is_some() {
            self.last_modified.clone_from(&poll.last_modified);
        }
        if poll.notifications.is_some() {
            self.full_read = Some(now);
        }
        self.next = Some(now + self.interval);
    }

    /// A read that failed: wait twice as long each time, up to
    /// [`MAX_BACKOFF`], so being offline costs next to nothing.
    pub fn fail(&mut self, now: Instant) {
        self.running = false;
        self.failures = self.failures.saturating_add(1);
        let factor = 1u32 << self.failures.min(8);
        self.next = Some(now + (self.interval * factor).min(MAX_BACKOFF));
    }

    /// The host said when to ask again, as it limited requests: the next
    /// read isn't before `at`.
    pub fn not_before(&mut self, at: Instant) {
        if self.next.is_some_and(|next| next < at) {
            self.next = Some(at);
        }
        self.held_until = self.held_until.max(Some(at));
    }

    /// Reads at the next look, without forgetting the validator, unless
    /// the host said to wait (see [`Self::not_before`]). A read in flight
    /// stays the one.
    pub fn read_now(&mut self) {
        self.next = None;
    }

    /// Reads at the next look even when the host said to wait, as asked
    /// for by hand with Refresh.
    pub fn read_now_anyway(&mut self) {
        self.next = None;
        self.held_until = None;
    }
}

/// Whether Bonsai is in front, and since when it isn't.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    inactive_since: Option<Instant>,
}

impl Activity {
    /// Records the app coming to the front or leaving it. Returns whether
    /// it just came back.
    pub fn set_active(&mut self, active: bool, now: Instant) -> bool {
        if active {
            self.inactive_since.take().is_some()
        } else {
            self.inactive_since.get_or_insert(now);
            false
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.inactive_since.is_none()
    }

    /// Whether inboxes are read now: while in front, and for
    /// [`IDLE_PAUSE`] after leaving.
    #[must_use]
    pub fn polls(&self, now: Instant) -> bool {
        self.inactive_since
            .is_none_or(|since| now.saturating_duration_since(since) < IDLE_PAUSE)
    }
}

/// One account's inbox.
pub struct Feed {
    pub connected: Connected,
    /// What the account's key is called here, such as `github.com/ada`.
    pub key: String,
    pub notifications: Vec<Notification>,
    /// Why the last read failed.
    pub error: Option<SharedString>,
    /// Whether a read has worked yet.
    pub loaded: bool,
    pub schedule: Schedule,
    /// Notifications marked read here, by id and `updated_at`, until the
    /// host stops listing them: a read that was under way, or a host that
    /// is still catching up, doesn't bring them back.
    dismissed: HashSet<(String, String)>,
    /// Whether what's read is kept on this Mac, for a host that keeps no
    /// read state (Bitbucket and Azure DevOps).
    local_reads: bool,
}

impl Feed {
    /// Takes the notifications `gone` picks off the list, for good unless
    /// they're updated.
    fn dismiss(&mut self, gone: impl Fn(&Notification) -> bool) {
        let dismissed = &mut self.dismissed;
        self.notifications.retain(|n| {
            let gone = gone(n);
            if gone {
                dismissed.insert((n.id.clone(), n.updated_at.clone()));
            }
            !gone
        });
    }
}

/// One repository's notifications, for the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The account the notifications came to.
    pub account: String,
    /// Such as `ada/engine`, or empty when the host didn't say.
    pub repository: String,
    /// The web host, such as `github.com`.
    pub host: String,
    pub url: Option<String>,
    pub notifications: Vec<Notification>,
}

/// A notification by its account and id.
pub type ItemId = (String, String);

pub struct GlobalInbox {
    env: HostedEnv,
    clock: Clock,
    accounts: Accounts,
    feeds: Vec<Feed>,
    activity: Activity,
    /// Notifications being marked read.
    marking: HashSet<ItemId>,
    /// Asked for from a system notification, for the front window to show.
    pending_open: Option<ItemId>,
    /// The count last put on the Dock icon.
    badge: usize,
    polls: Vec<Task<()>>,
    /// Looks at what's due every few seconds, once started.
    ticker: Option<Task<()>>,
}

impl GlobalInbox {
    #[must_use]
    pub fn new(env: HostedEnv, clock: Clock) -> Self {
        let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
        let mut this = Self {
            env,
            clock,
            accounts,
            feeds: Vec::new(),
            activity: Activity::default(),
            marking: HashSet::new(),
            pending_open: None,
            badge: 0,
            polls: Vec::new(),
            ticker: None,
        };
        this.sync_feeds();
        this
    }

    /// Reads now, then looks again every few seconds for as long as the
    /// inbox lives.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.tick(cx);
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, GlobalInbox::tick).is_err() {
                    break;
                }
            }
        }));
    }

    #[must_use]
    pub fn feeds(&self) -> &[Feed] {
        &self.feeds
    }

    #[must_use]
    pub fn activity(&self) -> Activity {
        self.activity
    }

    /// Unread notifications across every account.
    #[must_use]
    pub fn unread(&self) -> usize {
        self.feeds.iter().map(|feed| feed.notifications.len()).sum()
    }

    /// The count on the Dock icon.
    #[must_use]
    pub fn badge(&self) -> usize {
        self.badge
    }

    /// Whether any connected account has an inbox Bonsai reads.
    #[must_use]
    pub fn has_accounts(&self) -> bool {
        self.feeds.iter().any(|feed| self.can_read(feed))
    }

    /// Whether every account with an inbox has been read once.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.feeds
            .iter()
            .any(|feed| self.can_read(feed) && !feed.loaded && feed.error.is_none())
    }

    /// Why accounts couldn't be read, one line each.
    #[must_use]
    pub fn errors(&self) -> Vec<SharedString> {
        self.feeds
            .iter()
            .filter_map(|feed| {
                feed.error
                    .as_ref()
                    .map(|error| format!("{}: {error}", feed.key).into())
            })
            .collect()
    }

    #[must_use]
    pub fn is_marking(&self, account: &str, id: &str) -> bool {
        self.marking.contains(&(account.to_owned(), id.to_owned()))
    }

    #[must_use]
    pub fn find(&self, account: &str, id: &str) -> Option<&Notification> {
        self.feeds
            .iter()
            .find(|feed| feed.key == account)?
            .notifications
            .iter()
            .find(|n| n.id == id)
    }

    /// The account whose inbox holds `account`'s notifications, for its
    /// host.
    #[must_use]
    pub fn feed(&self, account: &str) -> Option<&Feed> {
        self.feeds.iter().find(|feed| feed.key == account)
    }

    /// Every unread notification, by repository: the repository with the
    /// newest first, and the newest first in each.
    #[must_use]
    pub fn groups(&self) -> Vec<Group> {
        let mut groups: Vec<Group> = Vec::new();
        for feed in &self.feeds {
            for notification in &feed.notifications {
                let repository = notification.repository.clone().unwrap_or_default();
                match groups
                    .iter_mut()
                    .find(|g| g.account == feed.key && g.repository == repository)
                {
                    Some(group) => group.notifications.push(notification.clone()),
                    None => groups.push(Group {
                        account: feed.key.clone(),
                        repository,
                        host: feed.connected.account.host.clone(),
                        url: notification.repository_url.clone(),
                        notifications: vec![notification.clone()],
                    }),
                }
            }
        }
        for group in &mut groups {
            group
                .notifications
                .sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        }
        // Newest first; ties by name, so the order holds still.
        groups.sort_by(|a, b| {
            let newest = |g: &Group| g.notifications[0].updated_at.clone();
            newest(b)
                .cmp(&newest(a))
                .then_with(|| a.repository.cmp(&b.repository))
        });
        groups
    }

    /// Takes the notification a system notification asked to show.
    pub fn take_pending_open(&mut self) -> Option<ItemId> {
        self.pending_open.take()
    }

    /// Asks the front window to show a notification.
    pub fn request_open(&mut self, item: ItemId, cx: &mut Context<Self>) {
        self.pending_open = Some(item);
        cx.notify();
    }

    /// Records Bonsai coming to the front or leaving it. Coming back reads
    /// whatever fell due while it was away, and retries failed reads.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let now = (self.clock)();
        if self.activity.set_active(active, now) {
            for feed in &mut self.feeds {
                // What was read on the host's website meanwhile goes at
                // the next read, which a validator would answer with
                // "nothing changed".
                feed.schedule.forget_validator();
                // Not before the host said, when it limited requests.
                if feed.error.is_some() && !feed.schedule.is_held(now) {
                    feed.schedule.read_now();
                }
            }
            self.tick(cx);
        }
    }

    /// Reads every inbox at the next look, as Refresh does.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        for feed in &mut self.feeds {
            feed.schedule.forget_validator();
            feed.schedule.read_now_anyway();
        }
        self.tick(cx);
    }

    /// Reads the inboxes that are due, unless Bonsai has been in the
    /// background too long.
    pub fn tick(&mut self, cx: &mut Context<Self>) {
        self.sync_feeds();
        let now = (self.clock)();
        if !self.activity.polls(now) {
            return;
        }
        let due: Vec<String> = self
            .feeds
            .iter()
            .filter(|feed| self.can_read(feed) && feed.schedule.is_due(now))
            .map(|feed| feed.key.clone())
            .collect();
        for key in due {
            self.poll(&key, cx);
        }
        self.polls.retain(|task| !task.is_ready());
    }

    fn can_read(&self, feed: &Feed) -> bool {
        account_provider(&feed.connected.account, self.env.client.clone())
            .can_list_all_notifications()
    }

    /// Follows the accounts file: a feed for each account, keeping what's
    /// read for the ones still there.
    fn sync_feeds(&mut self) {
        self.accounts = Accounts::load(self.env.accounts_path.clone(), self.env.store.clone());
        let mut feeds = Vec::new();
        for connected in self.accounts.list() {
            let key = feed_key(connected);
            match self.feeds.iter().position(|feed| feed.key == key) {
                Some(index) => {
                    // Signing in again may have changed how its token is
                    // sent.
                    let mut feed = self.feeds.swap_remove(index);
                    feed.connected = connected.clone();
                    feeds.push(feed);
                }
                None => feeds.push(Feed {
                    connected: connected.clone(),
                    key,
                    notifications: Vec::new(),
                    error: None,
                    loaded: false,
                    schedule: Schedule::default(),
                    dismissed: HashSet::new(),
                    local_reads: !account_provider(&connected.account, self.env.client.clone())
                        .keeps_read_state(),
                }),
            }
        }
        self.feeds = feeds;
        self.update_badge();
    }

    /// The token and provider for an account's feed.
    fn session(&self, key: &str) -> Option<(String, Box<dyn bonsai_providers::Provider>)> {
        let feed = self.feed(key)?;
        let token = match self.accounts.token(&feed.connected) {
            Some(token) => token,
            None if crate::http::replaying() => bonsai_keychain::Secret::new(""),
            None => return None,
        };
        Some((
            feed.connected.api_token(&token),
            account_provider(&feed.connected.account, self.env.client.clone()),
        ))
    }

    fn poll(&mut self, key: &str, cx: &mut Context<Self>) {
        let session = self.session(key);
        let now = (self.clock)();
        let Some(feed) = self.feeds.iter_mut().find(|feed| feed.key == key) else {
            return;
        };
        let Some((api, provider)) = session else {
            feed.error = Some("Sign in again in Accounts: Bonsai has no token for it.".into());
            feed.schedule.fail(now);
            cx.notify();
            return;
        };
        feed.schedule.start();
        let since = feed.schedule.validator(now).map(str::to_owned);
        let key = key.to_owned();
        self.polls.push(cx.spawn(async move |this, cx| {
            let result = provider.all_notifications(&api, since.as_deref()).await;
            let _ = this.update(cx, |this, cx| this.finish_poll(&key, result, cx));
        }));
    }

    /// Takes in one read of an account's inbox.
    pub fn finish_poll(
        &mut self,
        key: &str,
        result: Result<NotificationPoll, ProviderError>,
        cx: &mut Context<Self>,
    ) {
        let now = (self.clock)();
        let in_front = self.activity.is_active();
        let reads = self
            .feeds
            .iter()
            .any(|feed| feed.key == key && feed.local_reads)
            .then(|| InboxReads::load(&self.env.accounts_path));
        let Some(feed) = self.feeds.iter_mut().find(|feed| feed.key == key) else {
            return;
        };
        let mut arrived = Vec::new();
        match result {
            Ok(poll) => {
                feed.schedule.succeed(now, &poll);
                feed.error = None;
                if let Some(mut list) = poll.notifications {
                    if let Some(reads) = &reads {
                        list = reads.unread(key, list);
                    }
                    // Ones marked read here stay off the list while the
                    // host still lists them unchanged, and are forgotten
                    // once it doesn't.
                    let mut still = HashSet::new();
                    list.retain(|n| {
                        let key = (n.id.clone(), n.updated_at.clone());
                        if feed.dismissed.contains(&key) {
                            still.insert(key);
                            false
                        } else {
                            true
                        }
                    });
                    feed.dismissed = still;
                    if feed.loaded {
                        let known: HashSet<(&str, &str)> = feed
                            .notifications
                            .iter()
                            .map(|n| (n.id.as_str(), n.updated_at.as_str()))
                            .collect();
                        arrived = list
                            .iter()
                            .filter(|n| {
                                n.wants_attention()
                                    && !known.contains(&(n.id.as_str(), n.updated_at.as_str()))
                            })
                            .cloned()
                            .collect();
                    }
                    feed.notifications = list;
                    feed.loaded = true;
                }
            }
            Err(error) => {
                feed.schedule.fail(now);
                // A host that limits requests isn't asked before it says.
                if let Some(at) = error.retry_at() {
                    let wait =
                        Duration::from_secs(at.saturating_sub(crate::hosted::watch::epoch_now()))
                            .min(crate::hosted::watch::MAX_RETRY_AFTER);
                    feed.schedule.not_before(now + wait);
                }
                feed.error = Some(explain(&error, feed.connected.account.kind).into());
            }
        }
        // While Bonsai is in front, the Inbox and the badge say it.
        if !in_front {
            for notification in arrived {
                cx.show_system_notification(system_notification(key, &notification));
            }
        }
        self.update_badge();
        cx.notify();
    }

    fn update_badge(&mut self) {
        let unread = self.unread();
        if unread != self.badge {
            self.badge = unread;
            crate::dock::set_badge(unread);
        }
    }

    /// Takes notifications off the list once another view marked them
    /// read: the ones with these ids in `repository`.
    pub fn forget(&mut self, repository: &str, ids: &[String], cx: &mut Context<Self>) {
        for feed in &mut self.feeds {
            feed.dismiss(|n| ids.contains(&n.id) && n.repository.as_deref() == Some(repository));
        }
        self.update_badge();
        cx.notify();
    }

    /// Marks notifications of one account read on its host and takes them
    /// off the list. Calls `done` with the failure, if any.
    pub fn mark_read(
        &mut self,
        account: &str,
        ids: Vec<String>,
        cx: &mut Context<Self>,
        done: impl FnOnce(Option<String>, &mut App) + 'static,
    ) {
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.is_marking(account, id))
            .collect();
        if ids.is_empty() {
            return;
        }
        if self.mark_locally(account, |n| ids.contains(&n.id)) {
            cx.notify();
            // Later: the caller may be in the middle of updating itself.
            cx.defer(move |cx| done(None, cx));
            return;
        }
        let Some((api, provider)) = self.session(account) else {
            return;
        };
        for id in &ids {
            self.marking.insert((account.to_owned(), id.clone()));
        }
        cx.notify();
        let account = account.to_owned();
        self.polls.push(cx.spawn(async move |this, cx| {
            let mut marked = Vec::new();
            let mut failure = None;
            for id in &ids {
                match provider.mark_notification_read(&api, id).await {
                    Ok(()) => marked.push(id.clone()),
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                for id in &ids {
                    this.marking.remove(&(account.clone(), id.clone()));
                }
                if let Some(feed) = this.feeds.iter_mut().find(|feed| feed.key == account) {
                    feed.dismiss(|n| marked.contains(&n.id));
                }
                this.update_badge();
                cx.notify();
                done(failure, cx);
            });
        }));
    }

    /// For an account whose host keeps no read state: records the
    /// notifications `picked` chooses read on this Mac and takes them off
    /// the list. Returns whether the account is one.
    fn mark_locally(&mut self, account: &str, picked: impl Fn(&Notification) -> bool) -> bool {
        let Some(feed) = self
            .feeds
            .iter_mut()
            .find(|feed| feed.key == account && feed.local_reads)
        else {
            return false;
        };
        InboxReads::load(&self.env.accounts_path)
            .mark(account, feed.notifications.iter().filter(|n| picked(n)));
        feed.dismiss(picked);
        self.update_badge();
        true
    }

    /// Marks every account's notifications read, up to the newest one
    /// shown, so one that arrives meanwhile stays unread where the host
    /// can tell.
    pub fn mark_all_read(
        &mut self,
        cx: &mut Context<Self>,
        done: impl Fn(Option<String>, &mut App) + 'static,
    ) {
        let done = Arc::new(done);
        let keys: Vec<String> = self
            .feeds
            .iter()
            .filter(|feed| !feed.notifications.is_empty())
            .map(|feed| feed.key.clone())
            .collect();
        for key in keys {
            if self.mark_locally(&key, |_| true) {
                let done = done.clone();
                cx.defer(move |cx| done(None, cx));
                continue;
            }
            let Some((api, provider)) = self.session(&key) else {
                continue;
            };
            let Some(feed) = self.feeds.iter().find(|feed| feed.key == key) else {
                continue;
            };
            let shown: Vec<String> = feed.notifications.iter().map(|n| n.id.clone()).collect();
            let newest = feed
                .notifications
                .iter()
                .map(|n| n.updated_at.clone())
                .max();
            for id in &shown {
                self.marking.insert((key.clone(), id.clone()));
            }
            let done = done.clone();
            self.polls.push(cx.spawn(async move |this, cx| {
                let result = provider
                    .mark_all_notifications_read(&api, newest.as_deref())
                    .await;
                let _ = this.update(cx, |this, cx| {
                    for id in &shown {
                        this.marking.remove(&(key.clone(), id.clone()));
                    }
                    let failure = match result {
                        Ok(()) => {
                            if let Some(feed) = this.feeds.iter_mut().find(|f| f.key == key) {
                                feed.dismiss(|n| shown.contains(&n.id));
                            }
                            None
                        }
                        Err(error) => Some(error.to_string()),
                    };
                    this.update_badge();
                    cx.notify();
                    done(failure, cx);
                });
            }));
        }
        cx.notify();
    }
}

/// What an account is called in the inbox: `host/user`.
#[must_use]
pub fn feed_key(connected: &Connected) -> String {
    let key = connected.key();
    format!("{}/{}", key.host, key.account)
}

/// `host/path` of the repository a notification is about, to find its
/// local clone.
#[must_use]
pub fn notification_key(notification: &Notification) -> Option<String> {
    repository_key(notification.repository_url.as_deref()?)
}

/// A read's failure in words, with what to do about a token that can't
/// read notifications. A missing scope, SSO authorization or permission
/// the host named says so in the error's own words.
fn explain(error: &ProviderError, kind: ProviderKind) -> String {
    let text = error.to_string();
    if kind == ProviderKind::GitHub
        && (text.contains("not accessible by personal access token")
            || matches!(error, ProviderError::MissingPermission { .. }))
    {
        "This token can't read notifications. GitHub needs a classic token with the notifications or repo scope; fine-grained tokens can't.".to_owned()
    } else {
        text
    }
}

const TAG: &str = "bonsai.inbox";

/// The app's bundle identifier, which system notifications go out under.
pub const APP_ID: &str = "dev.bonsai.Bonsai";

/// A system notification for a review request or mention.
fn system_notification(account: &str, notification: &Notification) -> SystemNotification {
    let title = match &notification.repository {
        Some(repository) => format!("{} · {repository}", notification.reason),
        None => notification.reason.clone(),
    };
    SystemNotification {
        tag: format!("{TAG}\n{account}\n{}", notification.id).into(),
        title: title.into(),
        body: notification.title.clone().into(),
        actions: Vec::new(),
    }
}

/// The notification a system notification's tag names.
#[must_use]
pub fn tagged_item(tag: &str) -> Option<ItemId> {
    let mut parts = tag.splitn(3, '\n');
    (parts.next()? == TAG).then_some(())?;
    Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
}

struct GlobalInboxHandle(Entity<GlobalInbox>);

impl Global for GlobalInboxHandle {}

/// The app's inbox, once [`install`] ran.
#[must_use]
pub fn get(cx: &App) -> Option<Entity<GlobalInbox>> {
    cx.try_global::<GlobalInboxHandle>().map(|g| g.0.clone())
}

/// Sets `inbox` up as the app's, without starting it: tests step it by
/// hand.
pub fn set(inbox: Entity<GlobalInbox>, cx: &mut App) {
    cx.set_global(GlobalInboxHandle(inbox.clone()));
    // The platform keeps one handler, so CI's notifications answer here
    // too.
    cx.on_system_notification_response(move |response, cx| {
        if crate::ci_notify::respond(&response.tag, cx) {
            return;
        }
        if let Some(item) = tagged_item(&response.tag) {
            cx.activate(true);
            inbox.update(cx, |inbox, cx| inbox.request_open(item, cx));
        }
    });
}

/// Creates the app's inbox and starts reading it.
pub fn install(env: HostedEnv, cx: &mut App) -> Entity<GlobalInbox> {
    cx.set_app_identity(APP_ID, "Bonsai");
    let inbox = cx.new(|_| GlobalInbox::new(env, Arc::new(Instant::now)));
    set(inbox.clone(), cx);
    inbox.update(cx, GlobalInbox::start);
    inbox
}

#[cfg(test)]
mod tests;
