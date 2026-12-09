//! The account's unread notifications for a repository, against responses
//! shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, GitHub, GitLab, Gitea, Method, Notification, NotificationSubject, Provider, Response,
};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json, with_header};

fn rows(list: &[Notification]) -> Vec<(&str, &str, NotificationSubject, Option<u64>, &str)> {
    list.iter()
        .map(|n| {
            (
                n.id.as_str(),
                n.title.as_str(),
                n.subject,
                n.number,
                n.reason.as_str(),
            )
        })
        .collect()
}

#[test]
fn github_lists_and_marks_notifications_read() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/notifications?per_page=50",
            json(
                200,
                r#"[
  {"id":"11","unread":true,"reason":"review_requested","updated_at":"2026-12-02T09:00:00Z",
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}},
  {"id":"12","unread":true,"reason":"mention","updated_at":"2026-12-01T09:00:00Z",
   "subject":{"title":"Crash on open","url":"https://api.github.com/repos/ada/engine/issues/7","type":"Issue"}},
  {"id":"13","unread":true,"reason":"subscribed","updated_at":"2026-11-30T09:00:00Z",
   "subject":{"title":"v1.2","url":"https://api.github.com/repos/ada/engine/releases/99","type":"Release"}}
]"#,
            ),
        ),
        (
            Method::Patch,
            "https://api.github.com/notifications/threads/11",
            json(205, ""),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_list_notifications());
    let list = block_on(github.notifications("t", "ada/engine")).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (
                "11",
                "Add the sync bar",
                NotificationSubject::PullRequest,
                Some(42),
                "Review requested"
            ),
            (
                "12",
                "Crash on open",
                NotificationSubject::Issue,
                Some(7),
                "Mentioned"
            ),
            ("13", "v1.2", NotificationSubject::Release, None, "Watching"),
        ]
    );
    assert_eq!(
        list[0].web_url.as_deref(),
        Some("https://github.com/ada/engine/pull/42")
    );
    assert_eq!(
        list[2].web_url.as_deref(),
        Some("https://github.com/ada/engine/releases")
    );
    assert_eq!(list[0].repository.as_deref(), Some("ada/engine"));
    assert_eq!(
        list[0].repository_url.as_deref(),
        Some("https://github.com/ada/engine")
    );
    block_on(github.mark_notification_read("t", "11")).unwrap();
    assert!(client.finished());
}

#[test]
fn gitlab_lists_the_projects_todos() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/todos?state=pending&per_page=100",
            json(
                200,
                r#"[
  {"id":5,"project":{"path_with_namespace":"ada/engine"},"action_name":"review_requested","target_type":"MergeRequest",
   "target":{"iid":3,"title":"Faster graph"},"target_url":"https://gitlab.com/ada/engine/-/merge_requests/3",
   "body":"Faster graph","updated_at":"2026-12-02T09:00:00Z"},
  {"id":6,"project":{"path_with_namespace":"kernel/graph"},"action_name":"assigned","target_type":"Issue",
   "target":{"iid":1,"title":"Elsewhere"},"target_url":"https://gitlab.com/kernel/graph/-/issues/1",
   "body":"","updated_at":"2026-12-01T09:00:00Z"},
  {"id":7,"project":{"path_with_namespace":"ada/engine"},"action_name":"directly_addressed","target_type":"Issue",
   "target":{"iid":9,"title":"Docs"},"target_url":"https://gitlab.com/ada/engine/-/issues/9",
   "body":"@ada see this","updated_at":"2026-11-30T09:00:00Z"}
]"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/todos/5/mark_as_done",
            json(200, "{}"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_list_notifications());
    let list = block_on(gitlab.notifications("t", "ada/engine")).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (
                "5",
                "Faster graph",
                NotificationSubject::PullRequest,
                Some(3),
                "Review requested"
            ),
            (
                "7",
                "Docs",
                NotificationSubject::Issue,
                Some(9),
                "Mentioned"
            ),
        ]
    );
    block_on(gitlab.mark_notification_read("t", "5")).unwrap();
    assert!(client.finished());
}

#[test]
fn gitea_lists_and_marks_notifications_read() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/notifications?status-types=unread&limit=50",
            json(
                200,
                r#"[
  {"id":21,"unread":true,"updated_at":"2026-12-02T09:00:00Z",
   "subject":{"title":"Fix login","url":"https://codeberg.org/api/v1/repos/ada/engine/pulls/4",
   "html_url":"https://codeberg.org/ada/engine/pulls/4","type":"Pull","state":"merged"}}
]"#,
            ),
        ),
        (
            Method::Patch,
            "https://codeberg.org/api/v1/notifications/threads/21?to-status=read",
            json(205, "{}"),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_list_notifications());
    let list = block_on(gitea.notifications("t", "ada/engine")).unwrap();
    assert_eq!(
        rows(&list),
        vec![(
            "21",
            "Fix login",
            NotificationSubject::PullRequest,
            Some(4),
            "Merged"
        )]
    );
    assert_eq!(
        list[0].web_url.as_deref(),
        Some("https://codeberg.org/ada/engine/pulls/4")
    );
    block_on(gitea.mark_notification_read("t", "21")).unwrap();
    assert!(client.finished());
}

/// Bitbucket has no notifications: Bonsai makes them from pull requests
/// (`tests/pull_inbox.rs`), and keeps what's read itself.
#[test]
fn bitbucket_makes_its_notifications_and_keeps_no_read_state() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(bitbucket.can_list_notifications());
    assert!(!bitbucket.keeps_read_state());
    assert!(block_on(bitbucket.notifications("t", "ada/engine")).is_err());
    // Marking read asks nothing of the host, so works offline.
    block_on(bitbucket.mark_notification_read("t", "ada/engine#7")).unwrap();
}

fn repositories(list: &[Notification]) -> Vec<(Option<&str>, Option<&str>)> {
    list.iter()
        .map(|n| (n.repository.as_deref(), n.repository_url.as_deref()))
        .collect()
}

/// Two threads as GitHub's `GET /notifications` returns them: each with
/// its repository, trimmed to the fields Bonsai reads plus a few more.
const GITHUB_INBOX: &str = r#"[
  {"id":"31","unread":true,"reason":"review_requested","updated_at":"2026-12-08T10:00:00Z",
   "last_read_at":null,"url":"https://api.github.com/notifications/threads/31",
   "subscription_url":"https://api.github.com/notifications/threads/31/subscription",
   "repository":{"id":1296269,"node_id":"MDEwOlJlcG9zaXRvcnkxMjk2MjY5","name":"engine",
     "full_name":"ada/engine","private":false,"owner":{"login":"ada","id":1},
     "html_url":"https://github.com/ada/engine","url":"https://api.github.com/repos/ada/engine"},
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42",
     "latest_comment_url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}},
  {"id":"32","unread":true,"reason":"mention","updated_at":"2026-12-07T10:00:00Z",
   "last_read_at":"2026-12-01T10:00:00Z","url":"https://api.github.com/notifications/threads/32",
   "repository":{"id":7,"name":"graph","full_name":"kernel/graph","private":true,
     "html_url":"https://github.com/kernel/graph"},
   "subject":{"title":"Crash on open","url":"https://api.github.com/repos/kernel/graph/issues/7",
     "latest_comment_url":null,"type":"Issue"}}
]"#;

#[test]
fn github_reads_the_whole_inbox_and_asks_only_for_changes_after() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/notifications?per_page=50",
            with_header(
                with_header(json(200, GITHUB_INBOX), "X-Poll-Interval", "60"),
                "Last-Modified",
                "Tue, 08 Dec 2026 10:00:00 GMT",
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/notifications?per_page=50",
            with_header(
                Response {
                    status: 304,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
                "X-Poll-Interval",
                "120",
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_list_all_notifications());
    let poll = block_on(github.all_notifications("t", None)).unwrap();
    assert_eq!(poll.poll_interval, Some(60));
    assert_eq!(
        poll.last_modified.as_deref(),
        Some("Tue, 08 Dec 2026 10:00:00 GMT")
    );
    let list = poll.notifications.unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (
                "31",
                "Add the sync bar",
                NotificationSubject::PullRequest,
                Some(42),
                "Review requested"
            ),
            (
                "32",
                "Crash on open",
                NotificationSubject::Issue,
                Some(7),
                "Mentioned"
            ),
        ]
    );
    assert_eq!(
        repositories(&list),
        vec![
            (Some("ada/engine"), Some("https://github.com/ada/engine")),
            (
                Some("kernel/graph"),
                Some("https://github.com/kernel/graph")
            ),
        ]
    );
    assert_eq!(
        list[1].web_url.as_deref(),
        Some("https://github.com/kernel/graph/issues/7")
    );
    assert!(list[0].wants_attention() && list[1].wants_attention());

    // Unchanged: 304, nothing to replace, the validator kept.
    let poll =
        block_on(github.all_notifications("t", Some("Tue, 08 Dec 2026 10:00:00 GMT"))).unwrap();
    assert_eq!(poll.notifications, None);
    assert_eq!(poll.poll_interval, Some(120));
    assert_eq!(
        poll.last_modified.as_deref(),
        Some("Tue, 08 Dec 2026 10:00:00 GMT")
    );
    let sent = client.requests();
    assert_eq!(sent[0].header_value("If-Modified-Since"), None);
    assert_eq!(
        sent[1].header_value("If-Modified-Since"),
        Some("Tue, 08 Dec 2026 10:00:00 GMT")
    );
    assert!(client.finished());
}

#[test]
fn github_follows_the_inbox_pages_and_reports_a_refusal() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/notifications?per_page=50",
            with_header(
                json(200, GITHUB_INBOX),
                "Link",
                r#"<https://api.github.com/notifications?per_page=50&page=2>; rel="next""#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/notifications?per_page=50&page=2",
            json(
                200,
                r#"[{"id":"33","unread":true,"reason":"subscribed","updated_at":"2026-12-01T10:00:00Z",
                 "repository":{"full_name":"ada/engine","html_url":"https://github.com/ada/engine"},
                 "subject":{"title":"v1.2","url":"https://api.github.com/repos/ada/engine/releases/9","type":"Release"}}]"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/notifications?per_page=50",
            json(
                403,
                r#"{"message":"Resource not accessible by personal access token","documentation_url":"https://docs.github.com/rest/activity/notifications"}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let list = block_on(github.all_notifications("t", None))
        .unwrap()
        .notifications
        .unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(
        list[2].web_url.as_deref(),
        Some("https://github.com/ada/engine/releases")
    );
    let error = block_on(github.all_notifications("t", None)).unwrap_err();
    assert!(error.to_string().contains("not accessible"), "{error}");
    assert!(client.finished());
}

#[test]
fn github_marks_everything_seen_read() {
    let client = Recorded::new(vec![(
        Method::Put,
        "https://api.github.com/notifications",
        json(205, ""),
    )]);
    let github = GitHub::new(&client);
    block_on(github.mark_all_notifications_read("t", Some("2026-12-08T10:00:00Z"))).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "last_read_at": "2026-12-08T10:00:00Z", "read": true })
    );
}

#[test]
fn github_enterprise_reads_its_own_api() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://ghe.example.com/api/v3/notifications?per_page=50",
        json(
            200,
            r#"[{"id":"1","unread":true,"reason":"assign","updated_at":"2026-12-08T10:00:00Z",
             "repository":{"full_name":"core/app","html_url":"https://ghe.example.com/core/app"},
             "subject":{"title":"Fix it","url":"https://ghe.example.com/api/v3/repos/core/app/issues/3","type":"Issue"}}]"#,
        ),
    )]);
    let github = GitHub::enterprise(&client, "ghe.example.com");
    let list = block_on(github.all_notifications("t", None))
        .unwrap()
        .notifications
        .unwrap();
    assert_eq!(
        list[0].web_url.as_deref(),
        Some("https://ghe.example.com/core/app/issues/3")
    );
    assert_eq!(list[0].reason, "Assigned");
}

#[test]
fn gitlab_reads_every_projects_todos_and_marks_them_done() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/todos?state=pending&per_page=100",
            json(
                200,
                r#"[
  {"id":102,"project":{"id":3,"name":"Engine","name_with_namespace":"Ada / Engine","path":"engine",
     "path_with_namespace":"ada/engine"},
   "author":{"name":"Grace","username":"grace","id":2,"state":"active"},
   "action_name":"review_requested","target_type":"MergeRequest",
   "target":{"id":34,"iid":7,"project_id":3,"title":"Faster graph","state":"opened"},
   "target_url":"https://gitlab.com/ada/engine/-/merge_requests/7",
   "body":"Faster graph","state":"pending","created_at":"2026-12-08T09:00:00.000Z",
   "updated_at":"2026-12-08T09:00:00.000Z"},
  {"id":98,"project":{"id":9,"name":"Graph","name_with_namespace":"Kernel / Platform / Graph",
     "path":"graph","path_with_namespace":"kernel/platform/graph"},
   "action_name":"directly_addressed","target_type":"Issue",
   "target":{"id":12,"iid":4,"title":"Docs","state":"opened"},
   "target_url":"https://gitlab.com/kernel/platform/graph/-/issues/4",
   "body":"@ada see this","state":"pending","created_at":"2026-12-07T09:00:00.000Z",
   "updated_at":"2026-12-07T09:00:00.000Z"}
]"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/todos/mark_as_done",
            Response {
                status: 204,
                headers: Vec::new(),
                body: Vec::new(),
            },
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_list_all_notifications());
    let poll = block_on(gitlab.all_notifications("t", None)).unwrap();
    assert_eq!(poll.poll_interval, None);
    let list = poll.notifications.unwrap();
    assert_eq!(
        repositories(&list),
        vec![
            (Some("ada/engine"), Some("https://gitlab.com/ada/engine")),
            (
                Some("kernel/platform/graph"),
                Some("https://gitlab.com/kernel/platform/graph")
            ),
        ]
    );
    assert_eq!(list[1].reason, "Mentioned");
    block_on(gitlab.mark_all_notifications_read("t", None)).unwrap();
    assert!(client.finished());
}

#[test]
fn gitea_reads_the_whole_inbox_and_marks_it_read() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/notifications?status-types=unread&limit=50",
            json(
                200,
                r#"[
  {"id":41,"unread":true,"pinned":false,"updated_at":"2026-12-08T09:00:00Z",
   "url":"https://codeberg.org/api/v1/notifications/threads/41",
   "repository":{"id":5,"name":"engine","full_name":"ada/engine","private":false,
     "html_url":"https://codeberg.org/ada/engine","clone_url":"https://codeberg.org/ada/engine.git"},
   "subject":{"title":"Fix login","url":"https://codeberg.org/api/v1/repos/ada/engine/pulls/4",
     "html_url":"https://codeberg.org/ada/engine/pulls/4","latest_comment_url":"",
     "latest_comment_html_url":"","type":"Pull","state":"open"}},
  {"id":40,"unread":true,"pinned":false,"updated_at":"2026-12-07T09:00:00Z",
   "repository":{"id":6,"name":"docs","full_name":"forgejo/docs","html_url":"https://codeberg.org/forgejo/docs"},
   "subject":{"title":"Typo","url":"https://codeberg.org/api/v1/repos/forgejo/docs/issues/12",
     "html_url":"https://codeberg.org/forgejo/docs/issues/12","type":"Issue","state":"open"}}
]"#,
            ),
        ),
        (
            Method::Put,
            "https://codeberg.org/api/v1/notifications?status-types=unread&to-status=read&last_read_at=2026-12-08T09%3A00%3A00Z",
            json(205, "[]"),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_list_all_notifications());
    let list = block_on(gitea.all_notifications("t", None))
        .unwrap()
        .notifications
        .unwrap();
    assert_eq!(
        repositories(&list),
        vec![
            (Some("ada/engine"), Some("https://codeberg.org/ada/engine")),
            (
                Some("forgejo/docs"),
                Some("https://codeberg.org/forgejo/docs")
            ),
        ]
    );
    assert_eq!(list[1].number, Some(12));
    block_on(gitea.mark_all_notifications_read("t", Some("2026-12-08T09:00:00Z"))).unwrap();
    assert!(client.finished());
}

#[test]
fn bitbucket_reads_its_whole_inbox_from_the_host_but_marks_it_here() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(bitbucket.can_list_all_notifications());
    assert!(block_on(bitbucket.all_notifications("t", None)).is_err());
    block_on(bitbucket.mark_all_notifications_read("t", None)).unwrap();
}
