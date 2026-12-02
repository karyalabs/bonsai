//! Sending a review with the line comments held back for it, against
//! responses shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    DraftComment, GitHub, GitLab, Gitea, LineTarget, Method, Provider, Verdict,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

/// A request body as JSON, so key order doesn't matter.
fn body(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap()
}

fn drafts() -> Vec<DraftComment> {
    vec![
        DraftComment {
            target: LineTarget {
                path: "src/sync.rs".into(),
                old_path: None,
                old_line: None,
                new_line: Some(3),
            },
            body: "Name this".into(),
        },
        DraftComment {
            target: LineTarget {
                path: "src/sync.rs".into(),
                old_path: None,
                old_line: Some(7),
                new_line: None,
            },
            body: "Why remove it?".into(),
        },
    ]
}

#[test]
fn github_sends_a_review_with_its_comments_at_once() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/reviews",
        json(200, r#"{"id":1}"#),
    )]);
    let github = GitHub::new(&client);
    block_on(github.submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::RequestChanges),
        "A few things",
        &drafts(),
    ))
    .unwrap();
    assert_eq!(
        body(&client.requests()[0].body),
        serde_json::json!({
            "commit_id": "abc7",
            "event": "REQUEST_CHANGES",
            "body": "A few things",
            "comments": [
                {"path": "src/sync.rs", "line": 3, "side": "RIGHT", "body": "Name this"},
                {"path": "src/sync.rs", "line": 7, "side": "LEFT", "body": "Why remove it?"},
            ],
        })
    );
    assert!(client.finished());
}

#[test]
fn github_sends_comments_without_a_verdict() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/reviews",
        json(200, r#"{"id":1}"#),
    )]);
    let github = GitHub::new(&client);
    block_on(github.submit_review("t", "ada/engine", 7, "abc7", None, "", &drafts())).unwrap();
    assert_eq!(body(&client.requests()[0].body)["event"], "COMMENT");
}

#[test]
fn gitea_sends_a_review_with_its_comments_at_once() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://codeberg.org/api/v1/repos/ada/engine/pulls/7/reviews",
        json(200, r#"{"id":11,"comments_count":2}"#),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    block_on(gitea.submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::Approve),
        "",
        &drafts(),
    ))
    .unwrap();
    let sent = body(&client.requests()[0].body);
    assert_eq!(sent["event"], "APPROVED");
    assert_eq!(sent["comments"][0]["new_position"], 3);
    assert_eq!(sent["comments"][1]["old_position"], 7);
    assert!(client.finished());
}

#[test]
fn other_hosts_send_each_comment_then_the_comment_body() {
    // GitLab has no review API to batch with, so each comment goes on its
    // own and the message follows as a comment.
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/7",
            json(
                200,
                r#"{"diff_refs":{"base_sha":"base1","start_sha":"start1","head_sha":"abc7"}}"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/7/discussions",
            json(
                201,
                r#"{"id":"d1","notes":[{"body":"Name this","system":false,"author":{"username":"ada"},"created_at":"2026-12-02T09:00:00Z"}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/7/notes",
            json(
                201,
                r#"{"id":2,"body":"Thanks","author":{"username":"ada"},"created_at":"2026-12-02T09:00:00Z"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let one = &drafts()[..1];
    block_on(gitlab.submit_review("t", "ada/engine", 7, "abc7", None, "Thanks", one)).unwrap();
    assert!(client.finished());
}
