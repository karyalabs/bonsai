use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bonsai_keychain::{MemoryStore, Secret, TokenStore};
use bonsai_providers::{
    Account, BoxFuture, HttpClient, NotificationPoll, ProviderKind, Request, Response,
};
use gpui_kit::{AppContext as _, Entity, TestAppContext};

use super::{Activity, GlobalInbox, IDLE_PAUSE, MAX_BACKOFF, MIN_INTERVAL, Schedule, tagged_item};
use crate::{
    accounts::{Accounts, Connected, SignInMethod, accounts_path},
    hosted::HostedEnv,
};

fn poll(interval: Option<u64>, modified: Option<&str>) -> NotificationPoll {
    NotificationPoll {
        notifications: Some(Vec::new()),
        last_modified: modified.map(str::to_owned),
        poll_interval: interval,
    }
}

#[test]
fn reads_at_the_hosts_pace_but_never_more_than_once_a_minute() {
    let start = Instant::now();
    let mut schedule = Schedule::default();
    assert!(schedule.is_due(start));
    schedule.start();
    assert!(!schedule.is_due(start), "one read at a time");
    schedule.succeed(
        start,
        &poll(Some(20), Some("Tue, 08 Dec 2026 10:00:00 GMT")),
    );
    assert_eq!(schedule.interval(), MIN_INTERVAL);
    assert!(!schedule.is_due(start + Duration::from_secs(59)));
    assert!(schedule.is_due(start + MIN_INTERVAL));
    schedule.succeed(start, &poll(Some(300), None));
    assert_eq!(schedule.interval(), Duration::from_secs(300));
    // A 304 without the header keeps the validator.
    assert_eq!(
        schedule.last_modified(),
        Some("Tue, 08 Dec 2026 10:00:00 GMT")
    );
    schedule.read_now();
    assert!(schedule.is_due(start));
}

#[test]
fn backs_off_while_reads_fail() {
    let start = Instant::now();
    let mut schedule = Schedule::default();
    schedule.start();
    schedule.fail(start);
    assert_eq!(schedule.next(), Some(start + MIN_INTERVAL * 2));
    schedule.fail(start);
    assert_eq!(schedule.next(), Some(start + MIN_INTERVAL * 4));
    for _ in 0..10 {
        schedule.fail(start);
    }
    assert_eq!(schedule.next(), Some(start + MAX_BACKOFF));
    schedule.succeed(start, &poll(None, None));
    assert_eq!(schedule.next(), Some(start + MIN_INTERVAL));
}

#[test]
fn a_limited_inbox_is_not_read_before_the_host_says() {
    let start = Instant::now();
    let mut schedule = Schedule::default();
    schedule.start();
    schedule.fail(start);
    // The host said forty minutes: not in two, as after any failed read.
    let at = start + Duration::from_mins(40);
    schedule.not_before(at);
    assert_eq!(schedule.next(), Some(at));
    assert!(!schedule.is_due(start + Duration::from_mins(39)));
    assert!(schedule.is_due(at));
    // A time sooner than the wait already set doesn't bring it forward.
    schedule.fail(start);
    schedule.not_before(start + Duration::from_secs(5));
    assert_eq!(schedule.next(), Some(start + MIN_INTERVAL * 4));
}

#[test]
fn a_limited_inbox_waits_even_when_asked_to_read_now() {
    let start = Instant::now();
    let mut schedule = Schedule::default();
    schedule.start();
    schedule.fail(start);
    let at = start + Duration::from_mins(40);
    schedule.not_before(at);
    assert!(schedule.is_held(start));
    // Coming back to the front reads failed inboxes now: not this one.
    schedule.read_now();
    assert!(!schedule.is_due(start + Duration::from_mins(1)));
    assert!(schedule.is_due(at));
    assert!(!schedule.is_held(at));
    // Refresh, asked for by hand, reads it anyway.
    schedule.not_before(at);
    schedule.read_now_anyway();
    assert!(schedule.is_due(start));
    // A read that works forgets the wait.
    schedule.not_before(at);
    schedule.start();
    schedule.succeed(start, &poll(None, None));
    assert!(!schedule.is_held(start));
    assert!(schedule.is_due(start + MIN_INTERVAL));
}

#[test]
fn stops_reading_a_while_after_leaving_the_front() {
    let start = Instant::now();
    let mut activity = Activity::default();
    assert!(activity.polls(start));
    assert!(!activity.set_active(false, start));
    // Leaving again doesn't move when it left.
    activity.set_active(false, start + Duration::from_mins(10));
    assert!(activity.polls(start + IDLE_PAUSE.saturating_sub(Duration::from_secs(1))));
    assert!(!activity.polls(start + IDLE_PAUSE));
    assert!(activity.set_active(true, start + IDLE_PAUSE));
    assert!(activity.polls(start + IDLE_PAUSE * 4));
}

#[test]
fn system_notification_tags_name_their_item() {
    assert_eq!(
        tagged_item("bonsai.inbox\ngithub.com/ada\n31"),
        Some(("github.com/ada".to_owned(), "31".to_owned()))
    );
    assert_eq!(tagged_item("updater\nx\ny"), None);
}

/// Answers each request with the next response queued for the first key
/// its URL contains, and keeps what it was sent.
type Answer = Result<Response, String>;

#[derive(Default)]
struct Script {
    queues: Mutex<Vec<(&'static str, VecDeque<Answer>)>>,
    sent: Mutex<Vec<Request>>,
}

impl Script {
    fn push(&self, key: &'static str, response: Response) {
        self.answer(key, Ok(response));
    }

    fn answer(&self, key: &'static str, response: Answer) {
        let mut queues = self.queues.lock().unwrap();
        match queues.iter_mut().find(|(k, _)| *k == key) {
            Some((_, queue)) => queue.push_back(response),
            None => queues.push((key, VecDeque::from([response]))),
        }
    }

    fn sent(&self) -> Vec<Request> {
        self.sent.lock().unwrap().clone()
    }
}

impl HttpClient for Script {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.sent.lock().unwrap().push(request.clone());
        let next = self
            .queues
            .lock()
            .unwrap()
            .iter_mut()
            .find(|(key, queue)| request.url.contains(key) && !queue.is_empty())
            .and_then(|(_, queue)| queue.pop_front());
        Box::pin(async move {
            next.unwrap_or_else(|| Err(format!("unexpected request: {}", request.url)))
        })
    }
}

fn ok(body: &str, headers: &[(&str, &str)]) -> Response {
    Response {
        status: 200,
        headers: headers
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect(),
        body: body.as_bytes().to_vec(),
    }
}

fn not_modified() -> Response {
    Response {
        status: 304,
        headers: vec![("X-Poll-Interval".into(), "60".into())],
        body: Vec::new(),
    }
}

fn thread(id: &str, reason: &str, repo: &str, kind: &str, number: u64, at: &str) -> String {
    let path = if kind == "PullRequest" {
        "pulls"
    } else {
        "issues"
    };
    format!(
        r#"{{"id":"{id}","unread":true,"reason":"{reason}","updated_at":"{at}",
           "repository":{{"full_name":"{repo}","html_url":"https://github.com/{repo}"}},
           "subject":{{"title":"Thread {id}","url":"https://api.github.com/repos/{repo}/{path}/{number}","type":"{kind}"}}}}"#
    )
}

fn connect(root: &std::path::Path, store: &Arc<dyn TokenStore>, kind: ProviderKind, host: &str) {
    let api_url = match kind {
        ProviderKind::GitHub => "https://api.github.com".to_owned(),
        _ => format!("https://{host}/api/v4"),
    };
    let mut accounts = Accounts::load(accounts_path(root), store.clone());
    accounts
        .add(
            Connected {
                account: Account {
                    kind,
                    host: host.into(),
                    api_url,
                    username: "ada".into(),
                    display_name: None,
                    avatar_url: None,
                },
                method: SignInMethod::Token,
            },
            &Secret::new("t"),
        )
        .unwrap();
}

struct Harness {
    inbox: Entity<GlobalInbox>,
    client: Arc<Script>,
    store: Arc<dyn TokenStore>,
    now: Arc<Mutex<Instant>>,
    dir: tempfile::TempDir,
}

impl Harness {
    fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }
}

fn harness(cx: &mut TestAppContext, kinds: &[(ProviderKind, &str)]) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
    for (kind, host) in kinds {
        connect(dir.path(), &store, *kind, host);
    }
    let client = Arc::new(Script::default());
    let now = Arc::new(Mutex::new(Instant::now()));
    let clock = now.clone();
    let env = HostedEnv {
        accounts_path: accounts_path(dir.path()),
        store: store.clone(),
        client: client.clone(),
    };
    let inbox = cx.update(|cx| {
        let inbox = cx.new(|_| GlobalInbox::new(env, Arc::new(move || *clock.lock().unwrap())));
        cx.set_app_identity(super::APP_ID, "Bonsai");
        super::set(inbox.clone(), cx);
        inbox
    });
    Harness {
        inbox,
        client,
        store,
        now,
        dir,
    }
}

fn tick(cx: &mut TestAppContext, h: &Harness) {
    h.inbox.update(cx, GlobalInbox::tick);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn reads_every_account_and_groups_by_repository(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[
            (ProviderKind::GitHub, "github.com"),
            (ProviderKind::GitLab, "gitlab.example.com"),
        ],
    );
    h.client.push(
        "api.github.com/notifications",
        ok(
            &format!(
                "[{},{},{}]",
                thread(
                    "1",
                    "review_requested",
                    "ada/engine",
                    "PullRequest",
                    42,
                    "2026-12-08T10:00:00Z"
                ),
                thread(
                    "2",
                    "subscribed",
                    "kernel/graph",
                    "Issue",
                    7,
                    "2026-12-07T10:00:00Z"
                ),
                thread(
                    "3",
                    "mention",
                    "ada/engine",
                    "Issue",
                    9,
                    "2026-12-06T10:00:00Z"
                ),
            ),
            &[
                ("X-Poll-Interval", "60"),
                ("Last-Modified", "Tue, 08 Dec 2026 10:00:00 GMT"),
            ],
        ),
    );
    h.client.push(
        "gitlab.example.com/api/v4/todos",
        ok(
            r#"[{"id":5,"project":{"path_with_namespace":"team/site"},"action_name":"assigned",
                "target_type":"Issue","target":{"iid":3,"title":"Broken link"},
                "target_url":"https://gitlab.example.com/team/site/-/issues/3","body":"",
                "updated_at":"2026-12-07T12:00:00Z"}]"#,
            &[],
        ),
    );
    tick(cx, &h);
    h.inbox.read_with(cx, |inbox, _| {
        assert!(inbox.has_accounts());
        assert!(!inbox.is_loading());
        assert_eq!(inbox.unread(), 4);
        assert_eq!(inbox.badge(), 4);
        let groups = inbox.groups();
        // ada/engine first (newest), then team/site, then kernel/graph.
        let ids: Vec<(&str, Vec<&str>)> = groups
            .iter()
            .map(|g| {
                (
                    g.repository.as_str(),
                    g.notifications.iter().map(|n| n.id.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                ("ada/engine", vec!["1", "3"]),
                ("team/site", vec!["5"]),
                ("kernel/graph", vec!["2"]),
            ]
        );
        assert_eq!(inbox.groups()[1].host, "gitlab.example.com");
    });
    assert_eq!(h.client.sent().len(), 2);
}

#[gpui_kit::test]
fn waits_for_the_poll_interval_and_asks_only_for_changes(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    h.client.push(
        "/notifications",
        ok(
            &format!(
                "[{}]",
                thread(
                    "1",
                    "review_requested",
                    "ada/engine",
                    "PullRequest",
                    42,
                    "2026-12-08T10:00:00Z"
                )
            ),
            &[
                ("X-Poll-Interval", "120"),
                ("Last-Modified", "Tue, 08 Dec 2026 10:00:00 GMT"),
            ],
        ),
    );
    tick(cx, &h);
    assert_eq!(h.client.sent().len(), 1);
    h.advance(Duration::from_secs(90));
    tick(cx, &h);
    assert_eq!(h.client.sent().len(), 1, "the host asked for two minutes");
    h.advance(Duration::from_secs(30));
    h.client.push("/notifications", not_modified());
    tick(cx, &h);
    let sent = h.client.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].header_value("If-Modified-Since"),
        Some("Tue, 08 Dec 2026 10:00:00 GMT")
    );
    h.inbox.read_with(cx, |inbox, _| {
        assert_eq!(inbox.unread(), 1, "unchanged keeps the list");
        assert_eq!(
            inbox.feeds()[0].schedule.interval(),
            MIN_INTERVAL,
            "the 304 asked for a minute"
        );
    });
}

#[gpui_kit::test]
fn backs_off_offline_and_retries_on_return(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    h.client
        .answer("/notifications", Err("Could not resolve host".into()));
    tick(cx, &h);
    h.inbox.read_with(cx, |inbox, _| {
        assert_eq!(inbox.errors().len(), 1);
        assert!(inbox.errors()[0].contains("Could not resolve host"));
    });
    h.advance(MIN_INTERVAL);
    tick(cx, &h);
    assert_eq!(
        h.client.sent().len(),
        1,
        "waits twice as long after a failure"
    );
    // Leaving and coming back tries again at once.
    h.client.push("/notifications", ok("[]", &[]));
    h.inbox.update(cx, |inbox, cx| inbox.set_active(false, cx));
    h.inbox.update(cx, |inbox, cx| inbox.set_active(true, cx));
    cx.run_until_parked();
    assert_eq!(h.client.sent().len(), 2);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.errors().len(), 0));
}

#[gpui_kit::test]
fn coming_back_keeps_the_wait_a_rate_limit_asked_for(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    h.client.push(
        "/notifications",
        Response {
            status: 429,
            headers: vec![("Retry-After".into(), "2400".into())],
            body: Vec::new(),
        },
    );
    tick(cx, &h);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.errors().len(), 1));
    // Leaving and coming back doesn't ask before the host said.
    h.inbox.update(cx, |inbox, cx| inbox.set_active(false, cx));
    h.inbox.update(cx, |inbox, cx| inbox.set_active(true, cx));
    cx.run_until_parked();
    assert_eq!(h.client.sent().len(), 1, "held for forty minutes");
    // Refresh asks anyway.
    h.client.push("/notifications", ok("[]", &[]));
    h.inbox.update(cx, GlobalInbox::refresh);
    cx.run_until_parked();
    assert_eq!(h.client.sent().len(), 2);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.errors().len(), 0));
}

#[gpui_kit::test]
fn tells_the_system_about_new_review_requests_while_in_the_background(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    let first = thread(
        "1",
        "review_requested",
        "ada/engine",
        "PullRequest",
        42,
        "2026-12-08T10:00:00Z",
    );
    h.client
        .push("/notifications", ok(&format!("[{first}]"), &[]));
    tick(cx, &h);
    // The first read says nothing: it isn't news.
    assert_eq!(cx.shown_system_notifications().len(), 0);

    h.inbox.update(cx, |inbox, cx| inbox.set_active(false, cx));
    let mention = thread(
        "2",
        "mention",
        "kernel/graph",
        "Issue",
        7,
        "2026-12-08T11:00:00Z",
    );
    let watching = thread(
        "3",
        "subscribed",
        "kernel/graph",
        "Issue",
        8,
        "2026-12-08T11:00:00Z",
    );
    h.client.push(
        "/notifications",
        ok(&format!("[{mention},{watching},{first}]"), &[]),
    );
    h.advance(MIN_INTERVAL);
    tick(cx, &h);
    let shown = cx.shown_system_notifications();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].title.as_ref(), "Mentioned · kernel/graph");
    assert_eq!(shown[0].body.as_ref(), "Thread 2");
    assert_eq!(h.inbox.read_with(cx, |inbox, _| inbox.badge()), 3);

    // Clicking it asks the front window to show it.
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: shown[0].tag.clone(),
        action_id: None,
    });
    h.inbox.update(cx, |inbox, _| {
        assert_eq!(
            inbox.take_pending_open(),
            Some(("github.com/ada".to_owned(), "2".to_owned()))
        );
    });

    // Long in the background, it stops reading.
    h.advance(IDLE_PAUSE);
    tick(cx, &h);
    assert_eq!(h.client.sent().len(), 2);
}

#[gpui_kit::test]
fn marks_one_or_everything_read(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    h.client.push(
        "/notifications?",
        ok(
            &format!(
                "[{},{},{}]",
                thread(
                    "1",
                    "review_requested",
                    "ada/engine",
                    "PullRequest",
                    42,
                    "2026-12-08T10:00:00Z"
                ),
                thread(
                    "2",
                    "mention",
                    "kernel/graph",
                    "Issue",
                    7,
                    "2026-12-07T10:00:00Z"
                ),
                thread(
                    "3",
                    "subscribed",
                    "kernel/graph",
                    "Issue",
                    8,
                    "2026-12-06T10:00:00Z"
                ),
            ),
            &[],
        ),
    );
    tick(cx, &h);
    h.client.push("/notifications/threads/2", ok("", &[]));
    h.inbox.update(cx, |inbox, cx| {
        inbox.mark_read("github.com/ada", vec!["2".into()], cx, |_, _| {});
    });
    cx.run_until_parked();
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 2));
    h.client.push("api.github.com/notifications", ok("", &[]));
    h.inbox
        .update(cx, |inbox, cx| inbox.mark_all_read(cx, |_, _| {}));
    cx.run_until_parked();
    h.inbox.read_with(cx, |inbox, _| {
        assert_eq!(inbox.unread(), 0);
        assert_eq!(inbox.badge(), 0);
    });
    let sent = h.client.sent();
    let last = sent.last().unwrap();
    assert_eq!(last.method, bonsai_providers::Method::Put);
    let body: serde_json::Value = serde_json::from_slice(&last.body).unwrap();
    assert_eq!(body["last_read_at"], "2026-12-08T10:00:00Z");
}

const MODIFIED: &str = "Tue, 08 Dec 2026 10:00:00 GMT";

fn review(id: &str, at: &str) -> String {
    thread(id, "review_requested", "ada/engine", "PullRequest", 42, at)
}

#[gpui_kit::test]
fn reads_the_whole_list_again_on_refresh_and_every_so_often(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    let listed = || {
        ok(
            &format!("[{}]", review("1", "2026-12-08T10:00:00Z")),
            &[("Last-Modified", MODIFIED)],
        )
    };
    h.client.push("/notifications", listed());
    tick(cx, &h);
    h.advance(MIN_INTERVAL);
    h.client.push("/notifications", not_modified());
    tick(cx, &h);
    assert_eq!(
        h.client.sent()[1].header_value("If-Modified-Since"),
        Some(MODIFIED)
    );
    // Refresh asks for the list itself: GitHub says "not modified" for
    // one read on its website, which would stay listed here.
    h.client.push("/notifications", ok("[]", &[]));
    h.inbox.update(cx, GlobalInbox::refresh);
    cx.run_until_parked();
    assert_eq!(h.client.sent()[2].header_value("If-Modified-Since"), None);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));

    // So does a read once the list is older than FULL_READ_EVERY.
    h.advance(MIN_INTERVAL);
    h.client.push("/notifications", listed());
    tick(cx, &h);
    h.advance(MIN_INTERVAL);
    h.client.push("/notifications", not_modified());
    tick(cx, &h);
    assert_eq!(
        h.client.sent()[4].header_value("If-Modified-Since"),
        Some(MODIFIED)
    );
    h.advance(super::FULL_READ_EVERY);
    h.client.push("/notifications", ok("[]", &[]));
    tick(cx, &h);
    assert_eq!(h.client.sent()[5].header_value("If-Modified-Since"), None);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));
}

#[gpui_kit::test]
fn a_notification_marked_read_stays_gone_while_the_host_catches_up(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    let listed = |at: &str| ok(&format!("[{}]", review("1", at)), &[]);
    h.client
        .push("/notifications?", listed("2026-12-08T10:00:00Z"));
    tick(cx, &h);
    h.client.push("/notifications/threads/1", ok("", &[]));
    h.inbox.update(cx, |inbox, cx| {
        inbox.mark_read("github.com/ada", vec!["1".into()], cx, |_, _| {});
    });
    cx.run_until_parked();
    // The host still lists it, unchanged: it stays off the list.
    h.advance(MIN_INTERVAL);
    h.client
        .push("/notifications?", listed("2026-12-08T10:00:00Z"));
    tick(cx, &h);
    h.inbox.read_with(cx, |inbox, _| {
        assert_eq!(inbox.unread(), 0);
        assert_eq!(inbox.badge(), 0);
    });
    // Something new on it brings it back.
    h.advance(MIN_INTERVAL);
    h.client
        .push("/notifications?", listed("2026-12-08T11:00:00Z"));
    tick(cx, &h);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 1));
}

#[test]
fn explains_a_token_that_cant_read_the_inbox() {
    use bonsai_providers::Error;
    let fine_grained = Error::MissingPermission {
        host: "github.com".into(),
        permissions: vec!["Notifications (read)".into()],
    };
    assert!(super::explain(&fine_grained, ProviderKind::GitHub).contains("classic token"));
    // A missing scope the host named says which.
    let scope = Error::MissingScope {
        host: "gitlab.com".into(),
        scopes: vec!["read_api".into()],
    };
    assert!(super::explain(&scope, ProviderKind::GitLab).contains("the read_api scope"));
}

/// One Bitbucket read: a workspace with no pull requests of Ada's own,
/// and one repository where Grace's pull request 7 asks for her review,
/// with Grace's newest comment at `at`.
fn bitbucket_read(client: &Script, at: &str) {
    client.push(
        "2.0/user/workspaces",
        ok(r#"{"values":[{"workspace":{"slug":"analytical"}}]}"#, &[]),
    );
    client.push(
        "api.bitbucket.org/2.0/user",
        ok(r#"{"username":"ada","uuid":"{a-1}"}"#, &[]),
    );
    client.push(
        "/workspaces/analytical/pullrequests/",
        ok(r#"{"values":[]}"#, &[]),
    );
    client.push(
        "/repositories/analytical?role=member",
        ok(r#"{"values":[{"full_name":"analytical/engine"}]}"#, &[]),
    );
    client.push(
        "/repositories/analytical/engine/pullrequests?",
        ok(
            &format!(
                r#"{{"values":[{{"id":7,"title":"Tabs","state":"OPEN",
                  "author":{{"uuid":"{{g-2}}","display_name":"Grace"}},
                  "source":{{"branch":{{"name":"tabs"}}}},
                  "destination":{{"branch":{{"name":"main"}},"repository":{{"full_name":"analytical/engine"}}}},
                  "reviewers":[{{"uuid":"{{a-1}}"}}],
                  "participants":[{{"user":{{"uuid":"{{g-2}}"}},"role":"PARTICIPANT","approved":false,"state":null,"participated_on":"{at}"}}],
                  "created_on":"2026-12-01T09:00:00.000000+00:00","updated_on":"{at}",
                  "links":{{"html":{{"href":"https://bitbucket.org/analytical/engine/pull-requests/7"}}}}}}]}}"#
            ),
            &[],
        ),
    );
}

#[gpui_kit::test]
fn keeps_what_was_read_on_bitbucket_here_until_theres_news(cx: &mut TestAppContext) {
    let h = harness(cx, &[(ProviderKind::Bitbucket, "bitbucket.org")]);
    bitbucket_read(&h.client, "2026-12-05T10:00:00.000000+00:00");
    tick(cx, &h);
    h.inbox.read_with(cx, |inbox, _| {
        assert!(inbox.has_accounts());
        assert_eq!(inbox.errors(), Vec::<gpui_kit::SharedString>::new());
        let feed = inbox.feed("bitbucket.org/ada").unwrap();
        assert_eq!(feed.schedule.interval(), Duration::from_secs(300));
        let n = inbox
            .find("bitbucket.org/ada", "analytical/engine#7")
            .unwrap();
        assert_eq!(n.reason, "Review requested");
        assert_eq!(n.updated_at, "2026-12-05T10:00:00Z");
    });
    let asked = h.client.sent().len();

    // Marking read asks nothing of Bitbucket, and is kept on this Mac.
    let failure = Arc::new(Mutex::new(Some(Some("not called".to_owned()))));
    let seen = failure.clone();
    h.inbox.update(cx, |inbox, cx| {
        inbox.mark_read(
            "bitbucket.org/ada",
            vec!["analytical/engine#7".into()],
            cx,
            move |error, _| *seen.lock().unwrap() = Some(error),
        );
    });
    cx.run_until_parked();
    assert_eq!(*failure.lock().unwrap(), Some(None));
    assert_eq!(h.client.sent().len(), asked);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));
    let file = h.dir.path().join("inbox-read.json");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("analytical/engine#7")
    );

    // Read again, unchanged: it stays read.
    bitbucket_read(&h.client, "2026-12-05T10:00:00.000000+00:00");
    h.inbox.update(cx, GlobalInbox::refresh);
    cx.run_until_parked();
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));
    // A fresh inbox reads the same file.
    let env = HostedEnv {
        accounts_path: accounts_path(h.dir.path()),
        store: h.store.clone(),
        client: h.client.clone(),
    };
    bitbucket_read(&h.client, "2026-12-05T10:00:00.000000+00:00");
    let fresh = cx.new(|_| GlobalInbox::new(env, Arc::new(Instant::now)));
    fresh.update(cx, GlobalInbox::tick);
    cx.run_until_parked();
    fresh.read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));

    // Grace comments again: news, so it's unread again.
    bitbucket_read(&h.client, "2026-12-06T10:00:00.000000+00:00");
    h.inbox.update(cx, GlobalInbox::refresh);
    cx.run_until_parked();
    h.inbox.read_with(cx, |inbox, _| {
        assert_eq!(inbox.unread(), 1);
        assert_eq!(inbox.badge(), 1);
    });

    // Mark All Read too stays here, from the list as from anywhere.
    let asked = h.client.sent().len();
    let view = cx.new(|cx| crate::global_inbox_view::GlobalInboxView::new(h.inbox.clone(), cx));
    view.update(cx, crate::global_inbox_view::GlobalInboxView::mark_all_read);
    cx.run_until_parked();
    assert_eq!(h.client.sent().len(), asked);
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));
}

#[gpui_kit::test]
fn the_arrow_keys_move_through_every_repositorys_notifications(cx: &mut TestAppContext) {
    use crate::{global_inbox_view::GlobalInboxView, list_keys::ListMove};
    let h = harness(cx, &[(ProviderKind::GitHub, "github.com")]);
    h.client.push(
        "api.github.com/notifications",
        ok(
            &format!(
                "[{},{},{}]",
                thread(
                    "1",
                    "review_requested",
                    "ada/engine",
                    "PullRequest",
                    42,
                    "2026-12-08T10:00:00Z"
                ),
                thread(
                    "2",
                    "subscribed",
                    "kernel/graph",
                    "Issue",
                    7,
                    "2026-12-07T10:00:00Z"
                ),
                thread(
                    "3",
                    "mention",
                    "ada/engine",
                    "Issue",
                    9,
                    "2026-12-06T10:00:00Z"
                ),
            ),
            &[("X-Poll-Interval", "60")],
        ),
    );
    tick(cx, &h);
    let view = cx.new(|cx| GlobalInboxView::new(h.inbox.clone(), cx));
    let selected = |cx: &mut TestAppContext| {
        view.read_with(cx, |view, _| view.selected_id().map(|(_, id)| id.clone()))
    };
    let press = |cx: &mut TestAppContext, to: ListMove| {
        view.update(cx, |view, cx| view.move_selection(to, false, cx));
    };
    // In the order listed: ada/engine's two, newest first, then
    // kernel/graph's, across the headings between them.
    h.inbox.update(cx, |_, cx| cx.notify());
    assert_eq!(selected(cx).as_deref(), Some("1"));
    press(cx, ListMove::Down);
    assert_eq!(selected(cx).as_deref(), Some("3"));
    press(cx, ListMove::Down);
    assert_eq!(selected(cx).as_deref(), Some("2"));
    press(cx, ListMove::Down);
    assert_eq!(selected(cx).as_deref(), Some("2"));
    press(cx, ListMove::Up);
    assert_eq!(selected(cx).as_deref(), Some("3"));
    press(cx, ListMove::First);
    assert_eq!(selected(cx).as_deref(), Some("1"));
    press(cx, ListMove::Last);
    assert_eq!(selected(cx).as_deref(), Some("2"));
    // Nothing was marked read on the way.
    h.inbox
        .read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 3));
}
