//! Which files of a pull request you've viewed, kept on the host (GitHub),
//! and the commit your last review was of, against responses shaped like
//! the documented ones.

mod recorded;

use bonsai_providers::{GitHub, GitLab, LastReview, Method, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

fn variables(client: &Recorded, index: usize) -> serde_json::Value {
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[index].body).unwrap();
    assert!(sent["query"].as_str().is_some());
    sent
}

#[test]
fn github_reads_viewed_files_page_by_page() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"id":"PR_kwDOA7","files":{
                    "nodes":[
                      {"path":"src/sync.rs","viewerViewedState":"VIEWED"},
                      {"path":"src/bar.rs","viewerViewedState":"UNVIEWED"},
                      {"path":"README.md","viewerViewedState":"DISMISSED"}],
                    "pageInfo":{"hasNextPage":true,"endCursor":"Y3Vyc29yOjM="}}}}}}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"id":"PR_kwDOA7","files":{
                    "nodes":[{"path":"docs/guide.md","viewerViewedState":"VIEWED"}],
                    "pageInfo":{"hasNextPage":false,"endCursor":"Y3Vyc29yOjQ="}}}}}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_sync_viewed());
    let views = block_on(github.viewed_files("t", "ada/engine", 7)).unwrap();
    assert!(client.finished());
    assert_eq!(views.pull_id, "PR_kwDOA7");
    assert_eq!(views.viewed, ["src/sync.rs", "docs/guide.md"]);
    assert_eq!(views.changed, ["README.md"]);
    let first = variables(&client, 0);
    assert!(
        first["query"]
            .as_str()
            .unwrap()
            .contains("viewerViewedState")
    );
    assert_eq!(first["variables"]["owner"], "ada");
    assert_eq!(first["variables"]["name"], "engine");
    assert_eq!(first["variables"]["number"], 7);
    assert!(first["variables"]["after"].is_null());
    assert_eq!(variables(&client, 1)["variables"]["after"], "Y3Vyc29yOjM=");
}

#[test]
fn github_reports_a_missing_pull_request_and_graphql_errors() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, r#"{"data":{"repository":{"pullRequest":null}}}"#),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":null,"errors":[{"message":"Resource not accessible by integration"}]}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(block_on(github.viewed_files("t", "ada/engine", 7)).is_err());
    let error = block_on(github.set_file_viewed("t", "PR_kwDOA7", "src/sync.rs", true))
        .unwrap_err()
        .to_string();
    assert!(error.contains("Resource not accessible"), "{error}");
}

#[test]
fn github_marks_and_unmarks_a_file_viewed() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"markFileAsViewed":{"clientMutationId":null}}}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"unmarkFileAsViewed":{"clientMutationId":null}}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    block_on(github.set_file_viewed("t", "PR_kwDOA7", "src/sync.rs", true)).unwrap();
    block_on(github.set_file_viewed("t", "PR_kwDOA7", "src/sync.rs", false)).unwrap();
    let mark = variables(&client, 0);
    assert!(
        mark["query"]
            .as_str()
            .unwrap()
            .contains("markFileAsViewed(")
    );
    assert!(
        mark["query"]
            .as_str()
            .unwrap()
            .contains("pullRequestId: $id")
    );
    assert_eq!(mark["variables"]["id"], "PR_kwDOA7");
    assert_eq!(mark["variables"]["path"], "src/sync.rs");
    let unmark = variables(&client, 1);
    assert!(
        unmark["query"]
            .as_str()
            .unwrap()
            .contains("unmarkFileAsViewed(")
    );
}

#[test]
fn github_finds_the_commit_of_your_last_review() {
    let next = "https://api.github.com/repositories/7/pulls/7/reviews?per_page=100&page=2";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/reviews?per_page=100",
            with_header(
                json(
                    200,
                    r#"[
  {"id":1,"user":{"login":"ada"},"state":"CHANGES_REQUESTED","commit_id":"aaa1","submitted_at":"2026-11-10T09:00:00Z"},
  {"id":2,"user":{"login":"grace"},"state":"APPROVED","commit_id":"bbb2","submitted_at":"2026-11-11T09:00:00Z"}
]"#,
                ),
                "Link",
                &format!(r#"<{next}>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            next,
            json(
                200,
                r#"[
  {"id":3,"user":{"login":"Ada"},"state":"COMMENTED","commit_id":"ccc3","submitted_at":"2026-11-12T09:00:00Z"},
  {"id":4,"user":{"login":"ada"},"state":"PENDING","commit_id":"ddd4"},
  {"id":5,"user":null,"state":"COMMENTED","commit_id":"eee5"}
]"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/8/reviews?per_page=100",
            json(
                200,
                r#"[{"id":6,"user":{"login":"grace"},"state":"APPROVED","commit_id":"fff6"}]"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert_eq!(
        block_on(github.last_review("t", "ada/engine", 7, "ada")).unwrap(),
        Some(LastReview {
            commit: "ccc3".into(),
            submitted_at: Some("2026-11-12T09:00:00Z".into()),
        }),
        "the newest sent review, not a pending one"
    );
    assert_eq!(
        block_on(github.last_review("t", "ada/engine", 8, "ada")).unwrap(),
        None
    );
}

#[test]
fn github_lists_every_page_of_changed_files() {
    let next = "https://api.github.com/repositories/7/pulls/7/files?per_page=100&page=2";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/files?per_page=100",
            with_header(
                json(
                    200,
                    r#"[{"filename":"a.rs","status":"modified","additions":1,"deletions":0,"patch":"@@ -1 +1,2 @@\n a\n+b"}]"#,
                ),
                "Link",
                &format!(r#"<{next}>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            next,
            json(
                200,
                r#"[{"filename":"b.rs","status":"added","additions":2,"deletions":0}]"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let files = block_on(github.changed_files("t", "ada/engine", 7)).unwrap();
    let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.rs", "b.rs"]);
}

#[test]
fn other_hosts_keep_viewed_files_in_bonsai() {
    let client = Recorded::new(Vec::new());
    let gitlab = GitLab::new(&client);
    assert!(!gitlab.can_sync_viewed());
    assert!(block_on(gitlab.viewed_files("t", "team/engine", 4)).is_err());
    assert!(block_on(gitlab.set_file_viewed("t", "4", "a.rs", true)).is_err());
    assert_eq!(
        block_on(gitlab.last_review("t", "team/engine", 4, "ada")).unwrap(),
        None
    );
    assert_eq!(client.requests().len(), 0);
}
