//! Pull requests and issues on each provider, against responses shaped like
//! their documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, Error, GitHub, GitLab, Gitea, ItemKind, ItemQuery, ItemState, Method, Milestone,
    NewIssue, NewPullRequest, Provider, StateFilter,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

const GITHUB_PULLS: &str = r#"[
  {"number":7,"title":"Add the sync bar","body":"Fetches in the background.","user":{"login":"grace","avatar_url":"https://avatars.example/grace"},
   "state":"open","draft":false,"merged_at":null,"auto_merge":{"merge_method":"squash"},"head":{"ref":"feature/sync","repo":{"full_name":"ada/engine"}},
   "base":{"ref":"main","repo":{"full_name":"ada/engine"}},"labels":[{"name":"ui","color":"a2eeef"}],
   "created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/pull/7"},
  {"number":6,"title":"Try a new layout","body":null,"user":{"login":"linus","avatar_url":null},
   "state":"open","draft":true,"merged_at":null,"head":{"ref":"layout","repo":{"full_name":"linus/engine"}},
   "base":{"ref":"main","repo":{"full_name":"ada/engine"}},"labels":[],
   "created_at":"2026-11-09T09:00:00Z","updated_at":"2026-11-11T09:00:00Z","html_url":"https://github.com/ada/engine/pull/6"}
]"#;

#[test]
fn github_lists_pull_requests_and_issues() {
    let next = "https://api.github.com/repositories/7/pulls?state=open&page=2";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls?state=open&sort=updated&direction=desc&per_page=50",
            with_header(
                json(200, GITHUB_PULLS),
                "Link",
                &format!(r#"<{next}>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues?state=closed&sort=updated&direction=desc&per_page=50",
            json(
                200,
                r#"[
  {"number":9,"title":"Crash on empty repo","body":"Steps…","user":{"login":"margaret"},"state":"closed",
   "labels":[{"name":"bug","color":"d73a4a"}],"comments":3,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z",
   "html_url":"https://github.com/ada/engine/issues/9"},
  {"number":7,"title":"Add the sync bar","user":{"login":"grace"},"state":"closed","labels":[],"comments":0,
   "created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/pull/7",
   "pull_request":{"url":"https://api.github.com/repos/ada/engine/pulls/7"}}
]"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls",
            json(
                201,
                r#"{"number":8,"title":"Polish","body":"","user":{"login":"ada"},"state":"open","draft":true,"merged_at":null,
   "head":{"ref":"polish","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","repo":{"full_name":"ada/engine"}},
   "created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/ada/engine/pull/8"}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let page = block_on(github.pull_requests("t", "ada/engine", &ItemQuery::default())).unwrap();
    assert_eq!(page.next.as_deref(), Some(next));
    let [sync, layout] = page.items.as_slice() else {
        panic!("two pull requests")
    };
    assert_eq!((sync.number, sync.state), (7, ItemState::Open));
    assert_eq!(
        (sync.head.as_str(), sync.base.as_str()),
        ("feature/sync", "main")
    );
    assert_eq!(sync.head_fork, None);
    assert!(sync.auto_merge);
    assert!(!layout.auto_merge);
    assert_eq!(sync.labels[0].color.as_deref(), Some("a2eeef"));
    assert_eq!(layout.state, ItemState::Draft);
    assert_eq!(layout.head_fork.as_deref(), Some("linus/engine"));
    assert_eq!(layout.body, "");

    let issues = block_on(github.issues(
        "t",
        "ada/engine",
        &ItemQuery {
            state: StateFilter::Closed,
            cursor: None,
            search: None,
        },
    ))
    .unwrap();
    // The pull request GitHub lists as an issue is left out.
    assert_eq!(issues.items.len(), 1);
    assert_eq!(issues.items[0].state, ItemState::Closed);
    assert_eq!(issues.items[0].comments, Some(3));

    let created = block_on(github.create_pull_request(
        "t",
        "ada/engine",
        &NewPullRequest {
            title: "Polish".into(),
            body: String::new(),
            head: "polish".into(),
            head_repo: None,
            base: "main".into(),
            draft: true,
        },
    ))
    .unwrap();
    assert_eq!((created.number, created.state), (8, ItemState::Draft));
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    assert_eq!(sent["head"], "polish");
    assert_eq!(sent["draft"], true);
    assert_eq!(github.pull_request_ref(7).as_deref(), Some("pull/7/head"));
    assert!(client.finished());
}

#[test]
fn gitlab_reads_merge_requests_with_closed_and_merged_together() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fsub%2Fengine/merge_requests?state=all&order_by=updated_at&sort=desc&per_page=50",
            json(
                200,
                r#"[
  {"iid":3,"title":"Merged one","description":"Done","author":{"username":"ada","name":"Ada Lovelace","avatar_url":null},
   "state":"merged","draft":false,"source_branch":"a","target_branch":"main","source_project_id":1,"target_project_id":1,
   "labels":["backend"],"user_notes_count":2,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-03T09:00:00Z",
   "web_url":"https://gitlab.com/team/sub/engine/-/merge_requests/3"},
  {"iid":4,"title":"Still open","description":null,"author":{"username":"grace","name":"","avatar_url":null},
   "state":"opened","draft":true,"source_branch":"b","target_branch":"main","source_project_id":9,"target_project_id":1,
   "labels":[],"user_notes_count":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z",
   "web_url":"https://gitlab.com/team/sub/engine/-/merge_requests/4"}
]"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fsub%2Fengine/merge_requests",
            json(
                201,
                r#"{"iid":5,"title":"Draft: Polish","description":"","author":{"username":"ada"},"state":"opened","draft":true,
   "source_branch":"polish","target_branch":"main","created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z",
   "web_url":"https://gitlab.com/team/sub/engine/-/merge_requests/5"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let closed = block_on(gitlab.pull_requests(
        "t",
        "team/sub/engine",
        &ItemQuery {
            state: StateFilter::Closed,
            cursor: None,
            search: None,
        },
    ))
    .unwrap();
    assert_eq!(closed.items.len(), 1);
    assert_eq!(closed.items[0].state, ItemState::Merged);
    assert_eq!(closed.items[0].labels[0].name, "backend");
    assert_eq!(closed.items[0].author.name(), "Ada Lovelace");

    let created = block_on(gitlab.create_pull_request(
        "t",
        "team/sub/engine",
        &NewPullRequest {
            title: "Polish".into(),
            body: String::new(),
            head: "polish".into(),
            head_repo: None,
            base: "main".into(),
            draft: true,
        },
    ))
    .unwrap();
    assert_eq!(created.state, ItemState::Draft);
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert_eq!(sent["title"], "Draft: Polish");
    assert_eq!(sent["source_branch"], "polish");
    assert!(client.finished());
}

#[test]
fn bitbucket_reads_pull_requests_and_has_no_issues() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests?pagelen=50&sort=-updated_on&state=MERGED&state=DECLINED&state=SUPERSEDED",
        json(
            200,
            r#"{"values":[{"id":12,"title":"Old idea","description":"","author":{"display_name":"Ada Lovelace","nickname":"ada",
   "links":{"avatar":{"href":"https://avatar.example/ada.png"}}},"state":"DECLINED","source":{"branch":{"name":"idea"},
   "repository":{"full_name":"analytical/engine"}},"destination":{"branch":{"name":"main"}},"comment_count":1,
   "created_on":"2026-11-01T09:00:00.000000+00:00","updated_on":"2026-11-02T09:00:00.000000+00:00",
   "links":{"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/12"}}}],"next":null}"#,
        ),
    )]);
    let bitbucket = Bitbucket::new(&client);
    let closed = block_on(bitbucket.pull_requests(
        "t",
        "analytical/engine",
        &ItemQuery {
            state: StateFilter::Closed,
            cursor: None,
            search: None,
        },
    ))
    .unwrap();
    let pull = &closed.items[0];
    assert_eq!((pull.number, pull.state), (12, ItemState::Closed));
    assert_eq!(pull.author.username, "ada");
    assert_eq!(pull.comments, Some(1));
    assert_eq!(pull.head_fork, None);

    // Bitbucket Cloud has no issue tracker any more (CHANGE-3071): every
    // repository answers as one without, and nothing is asked.
    let none = block_on(bitbucket.issues("t", "analytical/engine", &ItemQuery::default()));
    assert_eq!(none.unwrap_err(), Error::NotFound);
    let new = NewIssue {
        title: "Docs".into(),
        body: "Write them".into(),
    };
    assert!(matches!(
        block_on(bitbucket.create_issue("t", "analytical/engine", &new)),
        Err(Error::Rejected(text)) if text.contains("issue tracker")
    ));
    assert!(matches!(
        block_on(bitbucket.comments("t", "analytical/engine", ItemKind::Issue, 2)),
        Err(Error::Rejected(_))
    ));
    assert!(matches!(
        block_on(bitbucket.set_open("t", "analytical/engine", ItemKind::Issue, 2, false)),
        Err(Error::Rejected(_))
    ));
    assert_eq!(bitbucket.pull_request_ref(12), None);
    assert!(client.finished());
}

#[test]
fn conversations_merges_and_new_issues_on_each_provider() {
    use bonsai_providers::{ItemKind, MergeMethod, MergeOptions, NewIssue};
    let issue = NewIssue {
        title: "Crash".into(),
        body: "Steps".into(),
    };
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues/7/comments?per_page=100",
            json(
                200,
                r#"[{"user":{"login":"grace","type":"User"},"body":"Looks good","created_at":"2026-11-12T09:00:00Z"},
                    {"user":{"login":"ci-bot","type":"Bot"},"body":"Coverage 90%","created_at":"2026-11-12T09:01:00Z"}]"#,
            ),
        ),
        // What reviewers wrote with their reviews joins the conversation,
        // where it was said: GitHub keeps it with the review.
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/reviews?per_page=100",
            json(
                200,
                r#"[{"id":80,"user":{"login":"linus","type":"User"},"body":"Needs a test","state":"CHANGES_REQUESTED","submitted_at":"2026-11-12T08:00:00Z"},
                    {"id":81,"user":{"login":"linus","type":"User"},"body":"","state":"APPROVED","submitted_at":"2026-11-12T10:00:00Z"},
                    {"id":82,"user":{"login":"review-bot","type":"Bot"},"body":"Automated review","state":"COMMENTED","submitted_at":"2026-11-12T10:30:00Z"},
                    {"id":83,"user":{"login":"ada","type":"User"},"body":"Not sent yet","state":"PENDING"}]"#,
            ),
        ),
        (
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/merge",
            json(200, r#"{"merged":true}"#),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/issues",
            json(
                201,
                r#"{"number":10,"title":"Crash","body":"Steps","user":{"login":"ada"},"state":"open","labels":[],"comments":0,
                   "created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/ada/engine/issues/10"}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&github_client);
    let comments = block_on(github.comments("t", "ada/engine", ItemKind::PullRequest, 7)).unwrap();
    assert_eq!(
        comments
            .iter()
            .map(|c| (c.author.username.as_str(), c.body.as_str()))
            .collect::<Vec<_>>(),
        [("linus", "Needs a test"), ("grace", "Looks good")],
        "bots, reviews without words and ones not sent are left out"
    );
    // A review's message isn't a comment to edit, delete or react to.
    assert_eq!(comments[0].id, "");
    block_on(github.merge_pull_request(
        "t",
        "ada/engine",
        7,
        &MergeOptions::new(MergeMethod::Squash),
    ))
    .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[2].body).unwrap();
    assert_eq!(sent["merge_method"], "squash");
    let created = block_on(github.create_issue("t", "ada/engine", &issue)).unwrap();
    assert_eq!(created.number, 10);
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues/3/notes?sort=desc&order_by=created_at&per_page=100",
            json(
                200,
                r#"[{"body":"Can't reproduce","system":false,"author":{"username":"grace","name":"Grace Hopper"},"created_at":"2026-11-12T10:00:00Z"},
                    {"body":"changed the description","system":true,"author":{"username":"ada"},"created_at":"2026-11-12T09:00:00Z"}]"#,
            ),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(200, r#"{"iid":4}"#),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    let notes = block_on(gitlab.comments("t", "team/engine", ItemKind::Issue, 3)).unwrap();
    assert_eq!(notes.len(), 1, "system notes are left out");
    assert_eq!(notes[0].author.name(), "Grace Hopper");
    block_on(gitlab.merge_pull_request(
        "t",
        "team/engine",
        4,
        &MergeOptions::new(MergeMethod::Squash),
    ))
    .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&gitlab_client.requests()[1].body).unwrap();
    assert_eq!(sent["squash"], true);
    assert!(gitlab_client.finished());

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/merge",
            json(200, r#"{"id":12}"#),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments?pagelen=100&sort=created_on",
            json(
                200,
                r#"{"values":[{"user":{"display_name":"Ada Lovelace","nickname":"ada"},"content":{"raw":"Merging"},"deleted":false,"created_on":"2026-11-12T09:00:00Z"},
                              {"user":{"display_name":"Grace Hopper"},"content":{"raw":""},"deleted":true,"created_on":"2026-11-12T09:00:00Z"}]}"#,
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&bitbucket_client);
    block_on(bitbucket.merge_pull_request(
        "t",
        "analytical/engine",
        12,
        &MergeOptions::new(MergeMethod::Rebase),
    ))
    .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&bitbucket_client.requests()[0].body).unwrap();
    assert_eq!(sent["merge_strategy"], "fast_forward");
    let comments =
        block_on(bitbucket.comments("t", "analytical/engine", ItemKind::PullRequest, 12)).unwrap();
    assert_eq!(comments.len(), 1, "deleted comments are left out");
    assert_eq!(comments[0].body, "Merging");
    assert!(bitbucket_client.finished());
}

#[test]
fn comments_closes_and_reopens_on_each_provider() {
    let github_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/issues/7/comments",
            json(
                201,
                r#"{"user":{"login":"ada","type":"User"},"body":"Thanks!","created_at":"2026-11-16T09:00:00Z"}"#,
            ),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/issues/7",
            json(200, r#"{"number":7,"state":"closed"}"#),
        ),
    ]);
    let github = GitHub::new(&github_client);
    let comment =
        block_on(github.add_comment("t", "ada/engine", ItemKind::PullRequest, 7, "Thanks!"))
            .unwrap();
    assert_eq!(comment.author.username, "ada");
    assert_eq!(comment.body, "Thanks!");
    block_on(github.set_open("t", "ada/engine", ItemKind::PullRequest, 7, false)).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[1].body).unwrap();
    assert_eq!(sent["state"], "closed");
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/notes",
            json(
                201,
                r#"{"body":"On it","system":false,"author":{"username":"ada","name":"Ada Lovelace"},"created_at":"2026-11-16T09:00:00Z"}"#,
            ),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues/3",
            json(200, r#"{"iid":3,"state":"opened"}"#),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    let note = block_on(gitlab.add_comment("t", "team/engine", ItemKind::PullRequest, 4, "On it"))
        .unwrap();
    assert_eq!(note.author.name(), "Ada Lovelace");
    block_on(gitlab.set_open("t", "team/engine", ItemKind::Issue, 3, true)).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&gitlab_client.requests()[1].body).unwrap();
    assert_eq!(sent["state_event"], "reopen");
    assert!(gitlab_client.finished());

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments",
            json(
                201,
                r#"{"user":{"display_name":"Ada Lovelace","nickname":"ada"},"content":{"raw":"Done"},"created_on":"2026-11-16T09:00:00Z"}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/decline",
            json(200, r#"{"id":12,"state":"DECLINED"}"#),
        ),
    ]);
    let bitbucket = Bitbucket::new(&bitbucket_client);
    let comment = block_on(bitbucket.add_comment(
        "t",
        "analytical/engine",
        ItemKind::PullRequest,
        12,
        "Done",
    ))
    .unwrap();
    assert_eq!(comment.body, "Done");
    let sent: serde_json::Value =
        serde_json::from_slice(&bitbucket_client.requests()[0].body).unwrap();
    assert_eq!(sent["content"]["raw"], "Done");
    block_on(bitbucket.set_open("t", "analytical/engine", ItemKind::PullRequest, 12, false))
        .unwrap();
    let reopen =
        block_on(bitbucket.set_open("t", "analytical/engine", ItemKind::PullRequest, 12, true));
    assert!(matches!(reopen, Err(Error::Rejected(_))));
    assert!(bitbucket_client.finished());
}

#[test]
fn reads_ci_checks_on_each_provider() {
    use bonsai_providers::CheckState;
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100",
            json(
                200,
                r#"{"total_count":3,"check_runs":[
              {"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/runs/1"},
              {"name":"macos","status":"in_progress","conclusion":null,"html_url":null},
              {"name":"lint","status":"completed","conclusion":"timed_out","html_url":null}]}"#,
            ),
        ),
        // Commit statuses are checks too; one a check run names already
        // isn't listed twice.
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/status?per_page=100",
            json(
                200,
                r#"{"state":"failure","statuses":[
              {"context":"ci/jenkins","state":"error","target_url":"https://ci.example.com/1","description":"Build errored"},
              {"context":"core","state":"pending","target_url":""},
              {"context":"deploy/preview","state":"pending","target_url":""}]}"#,
            ),
        ),
    ]);
    let checks = block_on(GitHub::new(&github_client).checks("t", "ada/engine", "abc123")).unwrap();
    let states: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.state)).collect();
    assert_eq!(
        states,
        [
            ("core", CheckState::Success),
            ("macos", CheckState::Pending),
            ("lint", CheckState::Failure),
            ("ci/jenkins", CheckState::Failure),
            ("deploy/preview", CheckState::Pending),
        ]
    );
    assert_eq!(checks[3].url.as_deref(), Some("https://ci.example.com/1"));
    assert_eq!(checks[4].url, None);
    assert_eq!(
        checks[0].url.as_deref(),
        Some("https://github.com/ada/engine/runs/1")
    );

    let gitlab_client = Recorded::new(vec![(
        Method::Get,
        "https://gitlab.com/api/v4/projects/team%2Fengine/repository/commits/abc123/statuses?per_page=100",
        json(
            200,
            r#"[{"name":"test","status":"failed","target_url":null},{"name":"deploy","status":"manual","target_url":null}]"#,
        ),
    )]);
    let checks =
        block_on(GitLab::new(&gitlab_client).checks("t", "team/engine", "abc123")).unwrap();
    assert_eq!(checks[0].state, CheckState::Failure);
    // A manual job waits to be run by hand; it neither passed nor failed.
    assert_eq!(checks[1].state, CheckState::Manual);

    let bitbucket_client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/analytical/engine/commit/abc123/statuses?pagelen=100",
        json(
            200,
            r#"{"values":[{"key":"build-1","name":"Pipeline #4","state":"SUCCESSFUL","url":"https://bitbucket.org/x"},{"key":"lint","state":"INPROGRESS"}]}"#,
        ),
    )]);
    let checks =
        block_on(Bitbucket::new(&bitbucket_client).checks("t", "analytical/engine", "abc123"))
            .unwrap();
    assert_eq!(checks[0].name, "Pipeline #4");
    assert_eq!(checks[1].name, "lint");
    assert_eq!(checks[1].state, CheckState::Pending);
}

#[test]
fn lists_changed_files_on_each_provider() {
    use bonsai_providers::FileChange;
    let github_client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/repos/ada/engine/pulls/7/files?per_page=100",
        json(
            200,
            r#"[{"filename":"src/sync.rs","status":"modified","additions":3,"deletions":1,"patch":"@@ -1 +1,3 @@\n-a\n+b\n+c\n+d"},
                {"filename":"docs/new.md","previous_filename":"docs/old.md","status":"renamed","additions":0,"deletions":0},
                {"filename":"logo.png","status":"added","additions":0,"deletions":0}]"#,
        ),
    )]);
    let files = block_on(GitHub::new(&github_client).changed_files("t", "ada/engine", 7)).unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].change, FileChange::Modified);
    assert!(files[0].patch.as_deref().unwrap().starts_with("@@"));
    assert_eq!(files[1].old_path.as_deref(), Some("docs/old.md"));
    assert_eq!(files[2].change, FileChange::Added);
    assert_eq!(files[2].patch, None);

    let gitlab_client = Recorded::new(vec![(
        Method::Get,
        "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/diffs?per_page=100",
        json(
            200,
            r#"[{"old_path":"a.rs","new_path":"a.rs","new_file":false,"renamed_file":false,"deleted_file":false,"diff":"@@ -1 +1,2 @@\n-x\n+y\n+z\n"},
                {"old_path":"gone.rs","new_path":"gone.rs","new_file":false,"renamed_file":false,"deleted_file":true,"diff":""}]"#,
        ),
    )]);
    let files = block_on(GitLab::new(&gitlab_client).changed_files("t", "team/engine", 4)).unwrap();
    assert_eq!((files[0].additions, files[0].deletions), (2, 1));
    assert_eq!(files[1].change, FileChange::Removed);
    assert_eq!(files[1].patch, None);

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/diffstat?pagelen=100",
            json(
                200,
                r#"{"values":[{"status":"renamed","lines_added":1,"lines_removed":0,"old":{"id":101,"path":"a.md"},"new":{"id":102,"path":"b.md"}},
                          {"status":"removed","lines_added":0,"lines_removed":9,"old":{"id":103,"path":"c.md"},"new":null}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/diff",
            json(
                200,
                "diff --git a/a.md b/b.md\nsimilarity index 90%\nrename from a.md\nrename to b.md\n--- a/a.md\n+++ b/b.md\n@@ -1 +1,2 @@\n x\n+y\ndiff --git a/c.md b/c.md\ndeleted file mode 100644\n--- a/c.md\n+++ /dev/null\n@@ -1,9 +0,0 @@\n-1\n",
            ),
        ),
    ]);
    let files =
        block_on(Bitbucket::new(&bitbucket_client).changed_files("t", "analytical/engine", 12))
            .unwrap();
    assert_eq!(files[0].path, "b.md");
    assert_eq!(files[0].old_path.as_deref(), Some("a.md"));
    assert_eq!(files[0].patch.as_deref(), Some("@@ -1 +1,2 @@\n x\n+y"));
    assert_eq!(files[1].path, "c.md");
    assert_eq!(files[1].deletions, 9);
    assert_eq!(files[1].patch.as_deref(), Some("@@ -1,9 +0,0 @@\n-1"));
}

#[test]
fn approves_and_requests_changes_on_each_provider() {
    use bonsai_providers::Verdict;
    let github_client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/reviews",
        json(200, r#"{"id":1,"state":"CHANGES_REQUESTED"}"#),
    )]);
    let github = GitHub::new(&github_client);
    block_on(github.review("t", "ada/engine", 7, Verdict::RequestChanges, "Add a test")).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[0].body).unwrap();
    assert_eq!(sent["event"], "REQUEST_CHANGES");
    assert_eq!(sent["body"], "Add a test");
    assert!(github.can_request_changes());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/approve",
            json(201, r#"{"id":4}"#),
        ),
        // Requesting changes needs GitLab 19.2; an older one is refused
        // before anything is sent.
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            json(200, r#"{"version":"17.11.2-ee","revision":"abc"}"#),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    block_on(gitlab.review("t", "team/engine", 4, Verdict::Approve, "")).unwrap();
    let refused = block_on(gitlab.review("t", "team/engine", 4, Verdict::RequestChanges, "x"));
    assert!(matches!(refused, Err(Error::Rejected(_))));
    assert!(gitlab.can_request_changes());
    assert!(gitlab_client.finished());

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/approve",
            json(200, r#"{"approved":true}"#),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments",
            json(
                201,
                r#"{"user":{"display_name":"Ada Lovelace"},"content":{"raw":"Nice"},"created_on":"2026-11-16T09:00:00Z"}"#,
            ),
        ),
    ]);
    block_on(Bitbucket::new(&bitbucket_client).review(
        "t",
        "analytical/engine",
        12,
        Verdict::Approve,
        "Nice",
    ))
    .unwrap();
    assert!(bitbucket_client.finished());
}

#[test]
fn reads_line_comments_on_each_provider() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/comments?per_page=100",
            json(
                200,
                r#"[{"id":104,"path":"src/a.rs","line":12,"start_line":10,"side":"RIGHT","user":{"login":"grace"},"body":"Rename?","created_at":"2026-11-12T09:00:00Z"},
                {"id":105,"path":"src/a.rs","line":4,"side":"LEFT","user":{"login":"ada"},"body":"Why remove?","created_at":"2026-11-12T09:00:00Z"},
                {"id":106,"path":"src/b.rs","line":null,"side":"RIGHT","user":{"login":"ada"},"body":"Outdated","created_at":"2026-11-12T09:00:00Z"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}"#,
            ),
        ),
    ]);
    let comments =
        block_on(GitHub::new(&github_client).line_comments("t", "ada/engine", 7)).unwrap();
    assert_eq!((comments[0].line, comments[0].old_line), (Some(12), None));
    assert_eq!(comments[0].start_line, Some(10));
    assert_eq!(comments[1].start_line, None);
    assert_eq!((comments[1].line, comments[1].old_line), (None, Some(4)));
    assert_eq!((comments[2].line, comments[2].old_line), (None, None));

    let gitlab_client = Recorded::new(vec![(
        Method::Get,
        "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/discussions?per_page=100",
        json(
            200,
            r#"[{"id":"d0","notes":[{"body":"Looks fine","system":false,"author":{"username":"ada"},"created_at":"2026-11-12T09:00:00Z"}]},
                {"id":"d2","notes":[{"body":"Off by one","system":false,"author":{"username":"grace"},"created_at":"2026-11-12T09:00:00Z",
                           "position":{"old_path":"a.rs","new_path":"a.rs","old_line":null,"new_line":7}}]}]"#,
        ),
    )]);
    let comments =
        block_on(GitLab::new(&gitlab_client).line_comments("t", "team/engine", 4)).unwrap();
    assert_eq!(comments.len(), 1, "only notes on lines");
    assert_eq!(comments[0].line, Some(7));

    let bitbucket_client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments?pagelen=100&sort=created_on",
        json(
            200,
            r#"{"values":[{"id":1,"user":{"display_name":"Ada Lovelace"},"content":{"raw":"General"},"created_on":"2026-11-12T09:00:00Z"},
                          {"id":2,"user":{"display_name":"Grace Hopper"},"content":{"raw":"Here"},"created_on":"2026-11-12T09:00:00Z","inline":{"id":107,"path":"b.md","from":3,"to":null}}]}"#,
        ),
    )]);
    let comments =
        block_on(Bitbucket::new(&bitbucket_client).line_comments("t", "analytical/engine", 12))
            .unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!((comments[0].line, comments[0].old_line), (None, Some(3)));
}

#[test]
fn comments_on_lines_on_each_provider() {
    use bonsai_providers::LineTarget;
    let added = LineTarget {
        path: "src/a.rs".into(),
        old_path: None,
        old_line: None,
        new_line: Some(12),
        start: None,
    };
    let removed = LineTarget {
        path: "src/a.rs".into(),
        old_path: None,
        old_line: Some(4),
        new_line: None,
        start: None,
    };
    let github_client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/comments",
        json(
            201,
            r#"{"id":108,"path":"src/a.rs","line":4,"side":"LEFT","user":{"login":"ada"},"body":"Keep this","created_at":"2026-11-16T09:00:00Z"}"#,
        ),
    )]);
    let comment = block_on(GitHub::new(&github_client).add_line_comment(
        "t",
        "ada/engine",
        7,
        "abc",
        &removed,
        "Keep this",
    ))
    .unwrap();
    assert_eq!(comment.old_line, Some(4));
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[0].body).unwrap();
    assert_eq!(sent["side"], "LEFT");
    assert_eq!(sent["commit_id"], "abc");

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4",
            json(
                200,
                r#"{"iid":4,"diff_refs":{"base_sha":"b1","start_sha":"s1","head_sha":"h1"}}"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/discussions",
            json(
                201,
                r#"{"id":"d3","notes":[{"body":"Nice","system":false,"author":{"username":"ada"},"created_at":"2026-11-16T09:00:00Z"}]}"#,
            ),
        ),
    ]);
    let comment = block_on(GitLab::new(&gitlab_client).add_line_comment(
        "t",
        "team/engine",
        4,
        "",
        &added,
        "Nice",
    ))
    .unwrap();
    assert_eq!(comment.line, Some(12));
    let sent: serde_json::Value =
        serde_json::from_slice(&gitlab_client.requests()[1].body).unwrap();
    assert_eq!(sent["position"]["head_sha"], "h1");
    assert_eq!(sent["position"]["new_line"], 12);
    assert!(sent["position"].get("old_line").is_none());

    let bitbucket_client = Recorded::new(vec![(
        Method::Post,
        "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments",
        json(
            201,
            r#"{"user":{"display_name":"Ada Lovelace"},"content":{"raw":"Hm"},"created_on":"2026-11-16T09:00:00Z","inline":{"id":109,"path":"src/a.rs","to":12}}"#,
        ),
    )]);
    block_on(Bitbucket::new(&bitbucket_client).add_line_comment(
        "t",
        "analytical/engine",
        12,
        "",
        &added,
        "Hm",
    ))
    .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&bitbucket_client.requests()[0].body).unwrap();
    assert_eq!(sent["inline"]["to"], 12);
}

#[test]
fn groups_and_replies_to_threads_on_each_provider() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/comments?per_page=100",
            json(
                200,
                r#"[{"id":10,"path":"a.rs","line":3,"side":"RIGHT","user":{"login":"grace"},"body":"Why?","created_at":"2026-11-12T09:00:00Z"},
                    {"id":11,"in_reply_to_id":10,"path":"a.rs","line":3,"side":"RIGHT","user":{"login":"ada"},"body":"Speed","created_at":"2026-11-12T10:00:00Z"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[
                    {"id":"PRRT_1","isResolved":true,"comments":{"nodes":[{"databaseId":10}]}}]}}}}}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls/7/comments/10/replies",
            json(
                201,
                r#"{"id":12,"in_reply_to_id":10,"path":"a.rs","line":3,"side":"RIGHT","user":{"login":"grace"},"body":"OK","created_at":"2026-11-12T11:00:00Z"}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&github_client);
    let comments = block_on(github.line_comments("t", "ada/engine", 7)).unwrap();
    assert_eq!(comments[0].thread, "10");
    assert_eq!(comments[1].thread, "10");
    assert!(comments[0].resolved, "GraphQL says the thread is resolved");
    let reply = block_on(github.reply_to_thread("t", "ada/engine", 7, "10", "OK")).unwrap();
    assert_eq!(reply.body, "OK");

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/discussions?per_page=100",
            json(
                200,
                r#"[{"id":"d1","notes":[
                    {"body":"Off by one","system":false,"resolved":true,"author":{"username":"grace"},"created_at":"2026-11-12T09:00:00Z","position":{"new_path":"a.rs","new_line":7}},
                    {"body":"Fixed","system":false,"resolved":true,"author":{"username":"ada"},"created_at":"2026-11-12T10:00:00Z","position":{"new_path":"a.rs","new_line":7}}]}]"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/discussions/d1/notes",
            json(
                201,
                r#"{"body":"Thanks","system":false,"author":{"username":"grace"},"created_at":"2026-11-12T11:00:00Z"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    let comments = block_on(gitlab.line_comments("t", "team/engine", 4)).unwrap();
    assert_eq!(comments.len(), 2);
    assert!(comments.iter().all(|c| c.thread == "d1" && c.resolved));
    block_on(gitlab.reply_to_thread("t", "team/engine", 4, "d1", "Thanks")).unwrap();

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments?pagelen=100&sort=created_on",
            json(
                200,
                r#"{"values":[
                  {"id":1,"user":{"display_name":"Grace Hopper"},"content":{"raw":"Typo"},"created_on":"2026-11-12T09:00:00Z","inline":{"id":110,"path":"b.md","to":2}},
                  {"id":2,"parent":{"id":1},"user":{"display_name":"Ada Lovelace"},"content":{"raw":"Fixed"},"created_on":"2026-11-12T10:00:00Z"},
                  {"id":3,"user":{"display_name":"Ada Lovelace"},"content":{"raw":"General"},"created_on":"2026-11-12T10:00:00Z"}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments",
            json(
                201,
                r#"{"id":4,"parent":{"id":1},"user":{"display_name":"Grace Hopper"},"content":{"raw":"Thanks"},"created_on":"2026-11-12T11:00:00Z"}"#,
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&bitbucket_client);
    let comments = block_on(bitbucket.line_comments("t", "analytical/engine", 12)).unwrap();
    assert_eq!(
        comments.len(),
        2,
        "the reply joins its thread; the general comment doesn't"
    );
    assert_eq!(comments[1].thread, "1");
    assert_eq!(comments[1].line, Some(2));
    block_on(bitbucket.reply_to_thread("t", "analytical/engine", 12, "1", "Thanks")).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&bitbucket_client.requests()[1].body).unwrap();
    assert_eq!(sent["parent"]["id"], 1);
}

#[test]
fn resolves_threads_on_each_provider() {
    let github_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[
                    {"id":"PRRT_9","isResolved":false,"comments":{"nodes":[{"databaseId":10}]}}]}}}}}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"resolveReviewThread":{"thread":{"id":"PRRT_9"}}}}"#,
            ),
        ),
    ]);
    block_on(GitHub::new(&github_client).set_thread_resolved("t", "ada/engine", 7, "10", true))
        .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[1].body).unwrap();
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("resolveReviewThread")
    );
    assert_eq!(sent["variables"]["id"], "PRRT_9");

    let gitlab_client = Recorded::new(vec![(
        Method::Put,
        "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/discussions/d1?resolved=false",
        json(200, r#"{"id":"d1"}"#),
    )]);
    block_on(GitLab::new(&gitlab_client).set_thread_resolved("t", "team/engine", 4, "d1", false))
        .unwrap();

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments/1/resolve",
            json(200, r#"{"type":"comment_resolution"}"#),
        ),
        (
            Method::Delete,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments/1/resolve",
            json(204, ""),
        ),
    ]);
    let bitbucket = Bitbucket::new(&bitbucket_client);
    block_on(bitbucket.set_thread_resolved("t", "analytical/engine", 12, "1", true)).unwrap();
    block_on(bitbucket.set_thread_resolved("t", "analytical/engine", 12, "1", false)).unwrap();
    assert!(bitbucket_client.finished());
    assert!(bitbucket.can_resolve_threads());
    assert!(GitHub::new(&github_client).can_resolve_threads());
    assert!(GitLab::new(&gitlab_client).can_resolve_threads());

    // Gitea's API has no way to: it says it can't, so Resolve isn't
    // offered, where every press of it used to fail.
    let gitea_client = Recorded::new(vec![]);
    let gitea = Gitea::new(&gitea_client, "codeberg.org");
    assert!(!gitea.can_resolve_threads());
    block_on(gitea.set_thread_resolved("t", "ada/engine", 7, "1", true)).unwrap_err();
    assert_eq!(gitea_client.requests().len(), 0);
}

#[test]
fn edits_titles_and_labels_on_each_provider() {
    use bonsai_providers::ItemEdit;
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/labels?per_page=100",
            json(
                200,
                r#"[{"name":"bug","color":"d73a4a"},{"name":"ui","color":"a2eeef"}]"#,
            ),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/issues/7",
            json(200, r#"{"number":7}"#),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.capabilities().labels);
    let labels = block_on(github.repo_labels("t", "ada/engine")).unwrap();
    assert_eq!(labels.len(), 2);
    assert_eq!(labels[0].name, "bug");
    assert_eq!(labels[0].color.as_deref(), Some("d73a4a"));
    let edit = ItemEdit {
        title: Some("Add the sync bar to the toolbar".to_owned()),
        body: None,
        labels: Some(vec!["bug".to_owned(), "ui".to_owned()]),
        base: None,
    };
    block_on(github.edit_item("t", "ada/engine", ItemKind::PullRequest, 7, &edit)).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[1].body).unwrap();
    assert_eq!(sent["title"], "Add the sync bar to the toolbar");
    assert_eq!(sent["labels"], serde_json::json!(["bug", "ui"]));
    // Nothing to change sends nothing.
    block_on(github.edit_item("t", "ada/engine", ItemKind::Issue, 7, &ItemEdit::default()))
        .unwrap();
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/labels?per_page=100",
            json(200, r##"[{"name":"backend","color":"#428BCA"}]"##),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4",
            json(200, r#"{"iid":4}"#),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    let labels = block_on(gitlab.repo_labels("t", "team/engine")).unwrap();
    assert_eq!(labels[0].color.as_deref(), Some("428BCA"));
    let edit = ItemEdit {
        title: None,
        body: None,
        labels: Some(vec!["backend".to_owned(), "ui".to_owned()]),
        base: None,
    };
    block_on(gitlab.edit_item("t", "team/engine", ItemKind::PullRequest, 4, &edit)).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&gitlab_client.requests()[1].body).unwrap();
    assert_eq!(sent["labels"], "backend,ui");
    assert!(sent.get("title").is_none());
    assert!(gitlab_client.finished());

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/2",
            json(200, r#"{"id":2,"title":"Crash","description":""}"#),
        ),
        (
            Method::Put,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/2",
            json(200, r#"{"id":2}"#),
        ),
    ]);
    let bitbucket = Bitbucket::new(&bitbucket_client);
    assert!(!bitbucket.capabilities().labels);
    let none = block_on(bitbucket.repo_labels("t", "analytical/engine")).unwrap();
    assert_eq!(none, []);
    let edit = ItemEdit {
        title: Some("Crash on start".to_owned()),
        body: None,
        labels: None,
        base: None,
    };
    block_on(bitbucket.edit_item("t", "analytical/engine", ItemKind::PullRequest, 2, &edit))
        .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&bitbucket_client.requests()[1].body).unwrap();
    assert_eq!(sent["title"], "Crash on start");
    let labelled = ItemEdit {
        title: None,
        body: None,
        labels: Some(vec!["bug".to_owned()]),
        base: None,
    };
    let refused = block_on(bitbucket.edit_item(
        "t",
        "analytical/engine",
        ItemKind::PullRequest,
        2,
        &labelled,
    ));
    assert!(matches!(refused, Err(Error::Rejected(_))));
    assert!(bitbucket_client.finished());
}

#[test]
fn runs_failed_checks_again_on_github_and_gitlab() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100",
            json(
                200,
                r#"{"total_count":4,"check_runs":[
                  {"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/actions/runs/40/job/1"},
                  {"name":"lint","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/41/job/2","details_url":"https://github.com/ada/engine/actions/runs/41/job/2"},
                  {"name":"test","status":"completed","conclusion":"timed_out","html_url":"https://github.com/ada/engine/actions/runs/41/job/3"},
                  {"name":"external","status":"completed","conclusion":"failure","html_url":"https://ci.example/build/9"}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/actions/runs/41/rerun-failed-jobs",
            json(201, "{}"),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_rerun_checks());
    let started = block_on(github.rerun_failed_checks("t", "ada/engine", "abc123")).unwrap();
    assert_eq!(started, 1);
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines?sha=abc123&per_page=20",
            json(
                200,
                r#"[{"id":90,"status":"failed"},{"id":89,"status":"success"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/90/retry",
            json(201, r#"{"id":90,"status":"pending"}"#),
        ),
    ]);
    let started =
        block_on(GitLab::new(&gitlab_client).rerun_failed_checks("t", "team/engine", "abc123"))
            .unwrap();
    assert_eq!(started, 1);
    assert!(gitlab_client.finished());

    let bitbucket_client = Recorded::new(Vec::new());
    let bitbucket = Bitbucket::new(&bitbucket_client);
    assert!(!bitbucket.can_rerun_checks());
    assert!(block_on(bitbucket.rerun_failed_checks("t", "analytical/engine", "abc123")).is_err());
}

#[test]
fn asks_for_reviewers_on_github_gitea_and_gitlab() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/assignees?per_page=100",
            json(
                200,
                r#"[{"login":"grace","avatar_url":null},{"login":"linus","avatar_url":null}]"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers",
            json(201, "{}"),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_request_reviewers());
    let people = block_on(github.reviewer_candidates("t", "ada/engine")).unwrap();
    assert_eq!(
        people
            .iter()
            .map(|p| p.username.as_str())
            .collect::<Vec<_>>(),
        ["grace", "linus"]
    );
    block_on(github.request_reviewers("t", "ada/engine", 7, &["grace".into()])).unwrap();
    let requests = github_client.requests();
    assert_eq!(
        String::from_utf8_lossy(&requests[1].body),
        r#"{"reviewers":["grace"]}"#
    );
    assert!(github_client.finished());

    let gitea_client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/assignees",
            json(
                200,
                r#"[{"id":3,"login":"grace","full_name":"Grace Hopper","avatar_url":null}]"#,
            ),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/7/requested_reviewers",
            json(201, "[]"),
        ),
    ]);
    let gitea = Gitea::new(&gitea_client, "codeberg.org");
    let people = block_on(gitea.reviewer_candidates("t", "ada/engine")).unwrap();
    assert_eq!(people[0].display_name.as_deref(), Some("Grace Hopper"));
    block_on(gitea.request_reviewers("t", "ada/engine", 7, &["grace".into()])).unwrap();
    assert!(gitea_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7",
            json(
                200,
                r#"{"iid":7,"reviewers":[{"id":11,"username":"linus"}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/users?username=grace",
            json(200, r#"[{"id":12,"username":"grace"}]"#),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7",
            json(200, "{}"),
        ),
    ]);
    block_on(GitLab::new(&gitlab_client).request_reviewers(
        "t",
        "team/engine",
        7,
        &["grace".into()],
    ))
    .unwrap();
    let requests = gitlab_client.requests();
    assert_eq!(
        String::from_utf8_lossy(&requests[2].body),
        r#"{"reviewer_ids":[11,12]}"#
    );
    assert!(gitlab_client.finished());
}

#[test]
fn assigns_pull_requests_and_issues() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues?state=open&sort=updated&direction=desc&per_page=50",
            json(
                200,
                r#"[{"number":4,"title":"Crash","body":null,"user":{"login":"grace"},"state":"open","labels":[],"assignees":[{"login":"linus"}],"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/4"}]"#,
            ),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/issues/4",
            json(200, "{}"),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_assign());
    let query = ItemQuery {
        state: StateFilter::Open,
        cursor: None,
        search: None,
    };
    let page = block_on(github.issues("t", "ada/engine", &query)).unwrap();
    assert_eq!(page.items[0].assignees, ["linus"]);
    let both = ["linus".to_owned(), "grace".to_owned()];
    block_on(github.set_assignees("t", "ada/engine", ItemKind::Issue, 4, &both)).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&github_client.requests()[1].body),
        r#"{"assignees":["linus","grace"]}"#
    );
    assert!(github_client.finished());

    let gitea_client = Recorded::new(vec![(
        Method::Patch,
        "https://codeberg.org/api/v1/repos/ada/engine/issues/7",
        json(201, "{}"),
    )]);
    block_on(Gitea::new(&gitea_client, "codeberg.org").set_assignees(
        "t",
        "ada/engine",
        ItemKind::PullRequest,
        7,
        &[],
    ))
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&gitea_client.requests()[0].body),
        r#"{"assignees":[]}"#
    );

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/users?username=grace",
            json(200, r#"[{"id":12,"username":"grace"}]"#),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7",
            json(200, "{}"),
        ),
    ]);
    block_on(GitLab::new(&gitlab_client).set_assignees(
        "t",
        "team/engine",
        ItemKind::PullRequest,
        7,
        &["grace".to_owned()],
    ))
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&gitlab_client.requests()[1].body),
        r#"{"assignee_ids":[12]}"#
    );
    assert!(gitlab_client.finished());
}

#[test]
fn edits_and_deletes_comments() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues/7/comments?per_page=100",
            json(
                200,
                r#"[{"id":901,"user":{"login":"ada","type":"User"},"body":"First","created_at":"2026-11-12T09:00:00Z"}]"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/reviews?per_page=100",
            json(200, "[]"),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/issues/comments/901",
            json(200, "{}"),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/issues/comments/901",
            json(204, ""),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/pulls/comments/31",
            json(200, "{}"),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/pulls/comments/31",
            json(204, ""),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_edit_comments());
    let comments = block_on(github.comments("t", "ada/engine", ItemKind::PullRequest, 7)).unwrap();
    assert_eq!(comments[0].id, "901");
    block_on(github.edit_comment("t", "ada/engine", ItemKind::PullRequest, 7, "901", "Second"))
        .unwrap();
    block_on(github.delete_comment("t", "ada/engine", ItemKind::PullRequest, 7, "901")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&github_client.requests()[2].body),
        r#"{"body":"Second"}"#
    );
    assert!(github.can_edit_line_comments());
    block_on(github.edit_line_comment("t", "ada/engine", 7, "31", "Line")).unwrap();
    block_on(github.delete_line_comment("t", "ada/engine", 7, "31")).unwrap();
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues/3/notes/55",
            json(200, "{}"),
        ),
        (
            Method::Delete,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7/notes/56",
            json(204, ""),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    block_on(gitlab.edit_comment("t", "team/engine", ItemKind::Issue, 3, "55", "Fixed")).unwrap();
    block_on(gitlab.delete_line_comment("t", "team/engine", 7, "56")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&gitlab_client.requests()[0].body),
        r#"{"body":"Fixed"}"#
    );
    assert!(gitlab_client.finished());

    let gitea_client = Recorded::new(vec![
        (
            Method::Patch,
            "https://codeberg.org/api/v1/repos/ada/engine/issues/comments/12",
            json(200, "{}"),
        ),
        (
            Method::Delete,
            "https://codeberg.org/api/v1/repos/ada/engine/issues/comments/12",
            json(204, ""),
        ),
    ]);
    let gitea = Gitea::new(&gitea_client, "codeberg.org");
    block_on(gitea.edit_comment("t", "ada/engine", ItemKind::Issue, 4, "12", "Fixed")).unwrap();
    block_on(gitea.delete_comment("t", "ada/engine", ItemKind::Issue, 4, "12")).unwrap();
    assert!(gitea_client.finished());
    assert!(!gitea.can_edit_line_comments());

    let bitbucket_client = Recorded::new(vec![
        (
            Method::Put,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/7/comments/88",
            json(200, "{}"),
        ),
        (
            Method::Delete,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/7/comments/89",
            json(204, ""),
        ),
    ]);
    let bitbucket = Bitbucket::new(&bitbucket_client);
    block_on(bitbucket.edit_comment(
        "t",
        "analytical/engine",
        ItemKind::PullRequest,
        7,
        "88",
        "Fixed",
    ))
    .unwrap();
    block_on(bitbucket.delete_comment("t", "analytical/engine", ItemKind::PullRequest, 7, "89"))
        .unwrap();
    // Bitbucket has no issues to comment on.
    assert!(matches!(
        block_on(bitbucket.delete_comment("t", "analytical/engine", ItemKind::Issue, 2, "89")),
        Err(Error::Rejected(_))
    ));
    assert_eq!(
        String::from_utf8_lossy(&bitbucket_client.requests()[0].body),
        r#"{"content":{"raw":"Fixed"}}"#
    );
    assert!(bitbucket_client.finished());
}

#[test]
fn reacts_to_comments_on_github() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues/7/comments?per_page=100",
            json(
                200,
                r#"[{"id":901,"user":{"login":"grace","type":"User"},"body":"Ship it","created_at":"2026-11-12T09:00:00Z",
                     "reactions":{"url":"x","total_count":3,"+1":2,"-1":0,"laugh":0,"hooray":1,"confused":0,"heart":0,"rocket":0,"eyes":0}}]"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/reviews?per_page=100",
            json(200, "[]"),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues/comments/901/reactions?content=%2B1&per_page=100",
            json(
                200,
                r#"[{"id":11,"user":{"login":"grace"},"content":"+1"},{"id":12,"user":{"login":"Ada"},"content":"+1"}]"#,
            ),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/issues/comments/901/reactions/12",
            json(204, ""),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues/comments/901/reactions?content=rocket&per_page=100",
            json(200, "[]"),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/issues/comments/901/reactions",
            json(201, r#"{"id":13}"#),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_react());
    let comments = block_on(github.comments("t", "ada/engine", ItemKind::PullRequest, 7)).unwrap();
    let counts: Vec<(&str, u32)> = comments[0]
        .reactions
        .iter()
        .map(|r| (r.content.as_str(), r.count))
        .collect();
    assert_eq!(counts, [("+1", 2), ("hooray", 1)]);
    assert!(
        !block_on(github.toggle_reaction(
            "t",
            "ada/engine",
            ItemKind::Issue,
            4,
            "901",
            "+1",
            "ada"
        ))
        .unwrap()
    );
    assert!(
        block_on(github.toggle_reaction(
            "t",
            "ada/engine",
            ItemKind::Issue,
            4,
            "901",
            "rocket",
            "ada"
        ))
        .unwrap()
    );
    assert_eq!(
        String::from_utf8_lossy(&client.requests()[5].body),
        r#"{"content":"rocket"}"#
    );
    assert!(client.finished());
}

/// A GitLab emoji reaction by `username`.
fn award(id: u64, name: &str, username: &str) -> String {
    format!(
        r#"{{"id":{id},"name":"{name}","user":{{"name":"{username}","username":"{username}","id":{id},"state":"active"}},"created_at":"2026-12-01T10:00:00.000Z","updated_at":"2026-12-01T10:00:00.000Z","awardable_id":301,"awardable_type":"Note"}}"#
    )
}

#[test]
fn reacts_to_comments_on_gitlab() {
    let notes = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7/notes";
    let awards = format!("{notes}/301/award_emoji");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{notes}?sort=desc&order_by=created_at&per_page=100"),
            json(
                200,
                r#"[{"id":302,"body":"Wait","system":false,"author":{"username":"linus"},"created_at":"2026-12-01T09:30:00Z"},
                    {"id":301,"body":"Ship it","system":false,"author":{"username":"grace"},"created_at":"2026-12-01T09:00:00Z"}]"#,
            ),
        ),
        (
            Method::Get,
            &format!("{awards}?per_page=100"),
            json(
                200,
                &format!(
                    "[{},{},{},{}]",
                    award(11, "thumbsup", "grace"),
                    award(12, "thumbsup", "ada"),
                    award(13, "laughing", "grace"),
                    award(14, "microphone", "grace")
                ),
            ),
        ),
        // A note whose reactions can't be read shows none.
        (
            Method::Get,
            &format!("{notes}/302/award_emoji?per_page=100"),
            json(404, r#"{"message":"404 Not found"}"#),
        ),
        (
            Method::Get,
            &format!("{awards}?per_page=100"),
            json(200, &format!("[{}]", award(12, "thumbsup", "ada"))),
        ),
        (Method::Delete, &format!("{awards}/12"), json(204, "")),
        (
            Method::Get,
            &format!("{awards}?per_page=100"),
            json(200, "[]"),
        ),
        (
            Method::Post,
            &awards,
            json(201, &award(15, "rocket", "ada")),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_react());
    let comments = block_on(gitlab.comments("t", "team/engine", ItemKind::PullRequest, 7)).unwrap();
    let counts: Vec<(&str, u32)> = comments[0]
        .reactions
        .iter()
        .map(|r| (r.content.as_str(), r.count))
        .collect();
    assert_eq!(counts, [("+1", 2), ("laugh", 1)]);
    assert_eq!(comments[1].reactions.len(), 0);
    let toggle = |content| {
        block_on(gitlab.toggle_reaction(
            "t",
            "team/engine",
            ItemKind::PullRequest,
            7,
            "301",
            content,
            "Ada",
        ))
        .unwrap()
    };
    assert!(!toggle("+1"));
    assert!(toggle("rocket"));
    assert_eq!(
        String::from_utf8_lossy(&client.requests()[6].body),
        r#"{"name":"rocket"}"#
    );
    assert!(client.finished());
}

#[test]
fn reacts_to_issue_notes_on_gitlab() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues/3/notes/41/award_emoji?per_page=100",
            json(200, &format!("[{}]", award(21, "tada", "grace"))),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues/3/notes/41/award_emoji",
            json(201, &award(22, "tada", "ada")),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    // Grace's party doesn't count as Ada's.
    assert!(
        block_on(gitlab.toggle_reaction(
            "t",
            "team/engine",
            ItemKind::Issue,
            3,
            "41",
            "hooray",
            "ada"
        ))
        .unwrap()
    );
    assert_eq!(
        String::from_utf8_lossy(&client.requests()[1].body),
        r#"{"name":"tada"}"#
    );
    assert!(client.finished());
}

/// A Gitea reaction by `login`.
fn gitea_reaction(content: &str, login: &str) -> String {
    format!(
        r#"{{"user":{{"id":1,"login":"{login}","full_name":"","email":"{login}@noreply.codeberg.org","avatar_url":"https://codeberg.org/avatars/1"}},"content":"{content}","created_at":"2026-12-01T10:00:00Z"}}"#
    )
}

#[test]
fn reacts_to_comments_on_gitea() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let reactions = format!("{repo}/issues/comments/401/reactions");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/issues/7/comments?limit=100"),
            json(
                200,
                r#"[{"id":401,"html_url":"https://codeberg.org/ada/engine/pulls/7#issuecomment-401","user":{"id":2,"login":"grace"},"body":"Ship it","created_at":"2026-12-01T09:00:00Z","updated_at":"2026-12-01T09:00:00Z"},
                    {"id":402,"html_url":"https://codeberg.org/ada/engine/pulls/7#issuecomment-402","user":{"id":3,"login":"linus"},"body":"Wait","created_at":"2026-12-01T09:30:00Z","updated_at":"2026-12-01T09:30:00Z"}]"#,
            ),
        ),
        // A review's message joins the conversation: Gitea's comments
        // leave it out.
        (
            Method::Get,
            &format!("{repo}/pulls/7/reviews?limit=50"),
            json(
                200,
                r#"[{"id":9,"user":{"id":3,"login":"linus"},"body":"Looks right","state":"APPROVED","submitted_at":"2026-12-01T09:15:00Z"},
                    {"id":10,"user":{"id":2,"login":"grace"},"body":"","state":"REQUEST_REVIEW","submitted_at":"2026-12-01T09:20:00Z"}]"#,
            ),
        ),
        (
            Method::Get,
            &reactions,
            json(
                200,
                &format!(
                    "[{},{},{}]",
                    gitea_reaction("heart", "grace"),
                    gitea_reaction("heart", "ada"),
                    gitea_reaction("eyes", "grace")
                ),
            ),
        ),
        // Gitea answers null for a comment with no reactions.
        (
            Method::Get,
            &format!("{repo}/issues/comments/402/reactions"),
            json(200, "null"),
        ),
        (
            Method::Get,
            &reactions,
            json(200, &format!("[{}]", gitea_reaction("heart", "ada"))),
        ),
        (Method::Delete, &reactions, json(200, "")),
        (Method::Get, &reactions, json(200, "null")),
        (
            Method::Post,
            &reactions,
            json(201, &gitea_reaction("+1", "ada")),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_react());
    let comments = block_on(gitea.comments("t", "ada/engine", ItemKind::PullRequest, 7)).unwrap();
    let counts: Vec<(&str, u32)> = comments[0]
        .reactions
        .iter()
        .map(|r| (r.content.as_str(), r.count))
        .collect();
    assert_eq!(counts, [("heart", 2), ("eyes", 1)]);
    // Linus's review, between the two comments, as he wrote it.
    assert_eq!(
        comments
            .iter()
            .map(|c| (c.author.username.as_str(), c.body.as_str(), c.id.as_str()))
            .collect::<Vec<_>>(),
        [
            ("grace", "Ship it", "401"),
            ("linus", "Looks right", ""),
            ("linus", "Wait", "402")
        ]
    );
    assert_eq!(comments[2].reactions.len(), 0);
    let toggle = |content| {
        block_on(gitea.toggle_reaction(
            "t",
            "ada/engine",
            ItemKind::PullRequest,
            7,
            "401",
            content,
            "ada",
        ))
        .unwrap()
    };
    assert!(!toggle("heart"));
    assert!(toggle("+1"));
    let sent = client.requests();
    // Gitea names the reaction to take back in the DELETE's body.
    assert_eq!(
        String::from_utf8_lossy(&sent[5].body),
        r#"{"content":"heart"}"#
    );
    assert_eq!(
        sent[5].header_value("Content-Type"),
        Some("application/json")
    );
    assert_eq!(
        String::from_utf8_lossy(&sent[7].body),
        r#"{"content":"+1"}"#
    );
    assert!(client.finished());
}

#[test]
fn puts_items_in_milestones() {
    let github_client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/issues?state=open&sort=updated&direction=desc&per_page=50",
            json(
                200,
                r#"[{"number":4,"title":"Crash","body":null,"user":{"login":"grace"},"state":"open","labels":[],"milestone":{"number":3,"title":"1.0","due_on":"2026-12-10T08:00:00Z"},"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/4"}]"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/milestones?state=open&sort=due_on&direction=asc&per_page=100",
            json(
                200,
                r#"[{"number":3,"title":"1.0","due_on":"2026-12-10T08:00:00Z"},{"number":5,"title":"Later","due_on":null}]"#,
            ),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/issues/4",
            json(200, "{}"),
        ),
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/issues/4",
            json(200, "{}"),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_set_milestone());
    let query = ItemQuery {
        state: StateFilter::Open,
        cursor: None,
        search: None,
    };
    let page = block_on(github.issues("t", "ada/engine", &query)).unwrap();
    let one = Milestone {
        id: 3,
        title: "1.0".to_owned(),
        due_on: Some("2026-12-10".to_owned()),
    };
    assert_eq!(page.items[0].milestone, Some(one.clone()));
    let milestones = block_on(github.milestones("t", "ada/engine")).unwrap();
    assert_eq!(milestones.len(), 2);
    assert_eq!(milestones[0], one);
    assert_eq!(milestones[1].due_on, None);
    block_on(github.set_milestone("t", "ada/engine", ItemKind::Issue, 4, Some(5))).unwrap();
    block_on(github.set_milestone("t", "ada/engine", ItemKind::Issue, 4, None)).unwrap();
    let requests = github_client.requests();
    assert_eq!(
        String::from_utf8_lossy(&requests[2].body),
        r#"{"milestone":5}"#
    );
    assert_eq!(
        String::from_utf8_lossy(&requests[3].body),
        r#"{"milestone":null}"#
    );
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/milestones?state=active&per_page=100",
            json(
                200,
                r#"[{"id":40,"iid":2,"title":"Someday","due_date":null},{"id":41,"iid":3,"title":"Beta","due_date":"2027-01-15"},{"id":42,"iid":4,"title":"Alpha","due_date":"2026-12-20"}]"#,
            ),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7",
            json(200, "{}"),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues/8",
            json(200, "{}"),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    let titles: Vec<String> = block_on(gitlab.milestones("t", "team/engine"))
        .unwrap()
        .into_iter()
        .map(|m| m.title)
        .collect();
    assert_eq!(titles, ["Alpha", "Beta", "Someday"]);
    block_on(gitlab.set_milestone("t", "team/engine", ItemKind::PullRequest, 7, Some(41))).unwrap();
    block_on(gitlab.set_milestone("t", "team/engine", ItemKind::Issue, 8, None)).unwrap();
    let requests = gitlab_client.requests();
    assert_eq!(
        String::from_utf8_lossy(&requests[1].body),
        r#"{"milestone_id":41}"#
    );
    assert_eq!(
        String::from_utf8_lossy(&requests[2].body),
        r#"{"milestone_id":0}"#
    );
    assert!(gitlab_client.finished());

    let gitea_client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/milestones?state=open&limit=50",
            json(
                200,
                r#"[{"id":9,"title":"v2","due_on":"2027-02-01T00:00:00Z"}]"#,
            ),
        ),
        (
            Method::Patch,
            "https://codeberg.org/api/v1/repos/ada/engine/issues/7",
            json(201, "{}"),
        ),
    ]);
    let gitea = Gitea::new(&gitea_client, "codeberg.org");
    let milestones = block_on(gitea.milestones("t", "ada/engine")).unwrap();
    assert_eq!(milestones[0].due_on.as_deref(), Some("2027-02-01"));
    block_on(gitea.set_milestone("t", "ada/engine", ItemKind::PullRequest, 7, None)).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&gitea_client.requests()[1].body),
        r#"{"milestone":0}"#
    );
    assert!(gitea_client.finished());

    let bitbucket_client = Recorded::new(Vec::new());
    assert!(!Bitbucket::new(&bitbucket_client).can_set_milestone());
}

#[test]
fn marks_titles_as_drafts_and_back() {
    use bonsai_providers::draft_title;
    assert_eq!(draft_title("Add sync", true, "Draft: "), "Draft: Add sync");
    assert_eq!(
        draft_title("WIP: Add sync", true, "Draft: "),
        "Draft: Add sync"
    );
    assert_eq!(
        draft_title("[Draft] wip: Add sync", false, "Draft: "),
        "Add sync"
    );
    assert_eq!(
        draft_title("Drafting docs", false, "WIP: "),
        "Drafting docs"
    );
}

#[test]
fn makes_pull_requests_drafts_and_ready() {
    let github_client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"id":"PR_7"}}}}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"markPullRequestReadyForReview":{"clientMutationId":null}}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_set_draft());
    let title = block_on(github.set_draft("t", "ada/engine", 7, false)).unwrap();
    assert_eq!(title, None);
    let sent = String::from_utf8_lossy(&github_client.requests()[1].body).into_owned();
    assert!(sent.contains("markPullRequestReadyForReview"), "{sent}");
    assert!(sent.contains(r#""id":"PR_7""#), "{sent}");
    assert!(github_client.finished());

    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7",
            json(200, r#"{"iid":7,"title":"Add sync"}"#),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7",
            json(200, "{}"),
        ),
    ]);
    let title =
        block_on(GitLab::new(&gitlab_client).set_draft("t", "team/engine", 7, true)).unwrap();
    assert_eq!(title.as_deref(), Some("Draft: Add sync"));
    assert_eq!(
        String::from_utf8_lossy(&gitlab_client.requests()[1].body),
        r#"{"title":"Draft: Add sync"}"#
    );

    let gitea_client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/7",
            json(200, r#"{"title":"WIP: Add sync"}"#),
        ),
        (
            Method::Patch,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/7",
            json(201, "{}"),
        ),
    ]);
    let title =
        block_on(Gitea::new(&gitea_client, "codeberg.org").set_draft("t", "ada/engine", 7, false))
            .unwrap();
    assert_eq!(title.as_deref(), Some("Add sync"));
}

#[test]
fn edits_descriptions_on_each_provider() {
    use bonsai_providers::ItemEdit;
    let edit = ItemEdit {
        body: Some("Fixes the **sync** bar.".to_owned()),
        ..ItemEdit::default()
    };
    let sent = |client: &Recorded| -> serde_json::Value {
        serde_json::from_slice(&client.requests()[0].body).unwrap()
    };

    let client = Recorded::new(vec![(
        Method::Patch,
        "https://api.github.com/repos/ada/engine/issues/7",
        json(200, "{}"),
    )]);
    block_on(GitHub::new(&client).edit_item("t", "ada/engine", ItemKind::PullRequest, 7, &edit))
        .unwrap();
    assert_eq!(
        sent(&client),
        serde_json::json!({"body": "Fixes the **sync** bar."})
    );

    let client = Recorded::new(vec![(
        Method::Put,
        "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4",
        json(200, "{}"),
    )]);
    block_on(GitLab::new(&client).edit_item("t", "team/engine", ItemKind::PullRequest, 4, &edit))
        .unwrap();
    assert_eq!(sent(&client)["description"], "Fixes the **sync** bar.");

    let client = Recorded::new(vec![(
        Method::Patch,
        "https://codeberg.org/api/v1/repos/ada/engine/issues/3",
        json(200, "{}"),
    )]);
    block_on(Gitea::new(&client, "codeberg.org").edit_item(
        "t",
        "ada/engine",
        ItemKind::Issue,
        3,
        &edit,
    ))
    .unwrap();
    assert_eq!(sent(&client)["body"], "Fixes the **sync** bar.");

    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/5",
            json(
                200,
                r#"{"id":5,"title":"Sync","description":"","reviewers":[{"uuid":"{l-3}"}]}"#,
            ),
        ),
        (
            Method::Put,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/5",
            json(200, "{}"),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    block_on(bitbucket.edit_item("t", "analytical/engine", ItemKind::PullRequest, 5, &edit))
        .unwrap();
    assert!(matches!(
        block_on(bitbucket.edit_item("t", "analytical/engine", ItemKind::Issue, 2, &edit)),
        Err(Error::Rejected(_))
    ));
    assert!(client.finished());
    let pull: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert_eq!(pull["description"], "Fixes the **sync** bar.");
    // Bitbucket drops the reviewers an edit leaves out.
    assert_eq!(pull["title"], "Sync");
    assert_eq!(pull["reviewers"][0]["uuid"], "{l-3}");
}

#[test]
fn opens_pull_requests_from_a_fork() {
    let fork = |head_repo: &str| NewPullRequest {
        title: "Fix a typo".into(),
        body: String::new(),
        head: "fix-typo".into(),
        head_repo: Some(head_repo.into()),
        base: "main".into(),
        draft: false,
    };
    let github_client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/grace/engine/pulls",
        json(
            201,
            r#"{"number":9,"title":"Fix a typo","body":null,"user":{"login":"ada"},"state":"open","draft":false,"merged_at":null,
   "head":{"ref":"fix-typo","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","repo":{"full_name":"grace/engine"}},
   "created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/grace/engine/pull/9"}"#,
        ),
    )]);
    let github = GitHub::new(&github_client);
    let created =
        block_on(github.create_pull_request("t", "grace/engine", &fork("ada/engine"))).unwrap();
    assert_eq!(created.head_fork.as_deref(), Some("ada/engine"));
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[0].body).unwrap();
    assert_eq!(sent["head"], "ada:fix-typo");
    assert!(github_client.finished());

    // GitLab makes it in the fork, aimed at the project by its id.
    let gitlab_client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/grace%2Fengine",
            json(200, r#"{"id":41,"path_with_namespace":"grace/engine"}"#),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests",
            json(
                201,
                r#"{"iid":5,"title":"Fix a typo","description":"","author":{"username":"ada"},"state":"opened","draft":false,
   "source_branch":"fix-typo","target_branch":"main","source_project_id":77,"target_project_id":41,
   "created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z",
   "web_url":"https://gitlab.com/grace/engine/-/merge_requests/5"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&gitlab_client);
    block_on(gitlab.create_pull_request("t", "grace/engine", &fork("ada/engine"))).unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&gitlab_client.requests()[1].body).unwrap();
    assert_eq!(sent["target_project_id"], 41);
    assert_eq!(sent["source_branch"], "fix-typo");
    assert!(gitlab_client.finished());
}
