//! The account's unread notifications for a repository, against responses
//! shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, GitHub, GitLab, Gitea, Method, Notification, NotificationSubject, Provider,
};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json};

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

#[test]
fn bitbucket_has_no_notifications() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(!bitbucket.can_list_notifications());
    assert!(block_on(bitbucket.notifications("t", "ada/engine")).is_err());
}
