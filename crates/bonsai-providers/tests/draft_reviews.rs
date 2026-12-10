//! Sending a review with the line comments held back for it, against
//! responses shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    DraftComment, GitHub, GitLab, Gitea, LineTarget, Method, Provider, Response, Verdict,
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
                start: None,
            },
            body: "Name this".into(),
        },
        DraftComment {
            target: LineTarget {
                path: "src/sync.rs".into(),
                old_path: None,
                old_line: Some(7),
                new_line: None,
                start: None,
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

const MR: &str = "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/7";

fn diff_refs() -> Response {
    json(
        200,
        r#"{"iid":7,"diff_refs":{"base_sha":"base1","start_sha":"start1","head_sha":"abc7"}}"#,
    )
}

fn draft_note(id: u64, note: &str) -> Response {
    json(
        201,
        &format!(
            r#"{{"id":{id},"author_id":23,"merge_request_id":11,"resolve_discussion":false,"discussion_id":null,"note":"{note}","commit_id":null,"line_code":null,"position":{{"base_sha":"base1","start_sha":"start1","head_sha":"abc7","old_path":"src/sync.rs","new_path":"src/sync.rs","position_type":"text","old_line":null,"new_line":3,"line_range":null}}}}"#
        ),
    )
}

fn version(version: &str) -> Response {
    json(
        200,
        &format!(r#"{{"version":"{version}","revision":"ceb07b24cb0","enterprise":true}}"#),
    )
}

#[test]
fn gitlab_sends_draft_notes_and_publishes_them_as_one_review() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("19.7.0-ee"),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(5, "Name this"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(6, "Why remove it?"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes/bulk_publish"),
            json(204, ""),
        ),
        (
            Method::Post,
            &format!("{MR}/approve"),
            json(201, r#"{"id":1}"#),
        ),
        (
            Method::Post,
            &format!("{MR}/notes"),
            json(
                201,
                r#"{"id":9,"body":"Looks good","author":{"username":"ada"},"created_at":"2026-12-02T09:00:00Z"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    block_on(gitlab.submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::Approve),
        "Looks good",
        &drafts(),
    ))
    .unwrap();
    let sent = &client.requests()[1..];
    assert_eq!(
        body(&sent[1].body),
        serde_json::json!({
            "note": "Name this",
            "position": {
                "position_type": "text",
                "base_sha": "base1",
                "start_sha": "start1",
                "head_sha": "abc7",
                "new_path": "src/sync.rs",
                "old_path": "src/sync.rs",
                "new_line": 3,
            },
        })
    );
    assert_eq!(body(&sent[2].body)["position"]["old_line"], 7);
    assert!(body(&sent[2].body)["position"].get("new_line").is_none());
    // Only this review's draft notes are published, with no review state:
    // approving is its own request.
    assert_eq!(body(&sent[3].body), serde_json::json!({ "ids": [5, 6] }));
    assert!(client.finished());
}

/// The review's line comments are published, then the approval is
/// refused: they're said to be sent, so sending the review again doesn't
/// post them twice.
#[test]
fn a_gitlab_review_whose_approval_fails_after_publishing_says_its_comments_went() {
    use bonsai_providers::Error;

    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("19.7.0-ee"),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(5, "Name this"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(6, "Why remove it?"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes/bulk_publish"),
            json(204, ""),
        ),
        (
            Method::Post,
            &format!("{MR}/approve"),
            json(401, r#"{"message":"401 Unauthorized"}"#),
        ),
        // GitLab's 401 here is a refusal to approve, with a token that
        // still works.
        (
            Method::Get,
            "https://gitlab.com/api/v4/user",
            json(200, r#"{"id":1,"username":"ada","name":"Ada"}"#),
        ),
    ]);
    let error = block_on(GitLab::new(&client).submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::Approve),
        "",
        &drafts(),
    ))
    .unwrap_err();
    // Before, the 401 alone: the review was kept whole, and sending it
    // again published both comments a second time.
    let Error::PartlySent { sent: 2, error } = error else {
        panic!("{error:?}");
    };
    // And what stopped it is the approval, not the sign-in.
    assert!(
        error.to_string().contains("approve this merge request"),
        "{error}"
    );
    assert!(client.finished());
}

#[test]
fn gitlab_requests_changes_when_it_publishes_the_review() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("19.2.1-ee"),
        ),
        // Before 19.7 every pending draft note is published, so there must
        // be no others.
        (
            Method::Get,
            &format!("{MR}/draft_notes?per_page=1"),
            json(200, "[]"),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(5, "Name this"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes/bulk_publish"),
            json(204, ""),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_request_changes());
    block_on(gitlab.submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::RequestChanges),
        "A few things",
        &drafts()[..1],
    ))
    .unwrap();
    assert_eq!(
        body(&client.requests()[4].body),
        serde_json::json!({
            "ids": [5],
            "reviewer_state": "requested_changes",
            "note": "A few things",
        })
    );
    assert!(client.finished());
}

#[test]
fn gitlab_requests_changes_without_comments() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("20.0.0-pre"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes/bulk_publish"),
            json(204, ""),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    block_on(gitlab.review("t", "ada/engine", 7, Verdict::RequestChanges, "Needs tests")).unwrap();
    assert_eq!(
        body(&client.requests()[1].body),
        serde_json::json!({
            "ids": [],
            "reviewer_state": "requested_changes",
            "note": "Needs tests",
        })
    );
    assert!(client.finished());
}

#[test]
fn an_older_gitlab_says_it_cant_request_changes_before_sending_anything() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://gitlab.example.com/api/v4/version",
        version("18.11.3-ee"),
    )]);
    let gitlab = GitLab::self_managed(&client, "gitlab.example.com");
    let error = block_on(gitlab.submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::RequestChanges),
        "A few things",
        &drafts(),
    ))
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Requesting changes needs GitLab 19.2 or later, and gitlab.example.com runs 18.11.3-ee. Leave a comment instead."
    );
    assert!(client.finished());
}

#[test]
fn a_gitlab_without_draft_notes_gets_each_comment_then_the_comment_body() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("15.8.0-ee"),
        ),
        (
            Method::Get,
            &format!("{MR}/draft_notes?per_page=1"),
            json(404, r#"{"error":"404 Not Found"}"#),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            json(404, r#"{"error":"404 Not Found"}"#),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/discussions"),
            json(
                201,
                r#"{"id":"d1","notes":[{"body":"Name this","system":false,"author":{"username":"ada"},"created_at":"2026-12-02T09:00:00Z"}]}"#,
            ),
        ),
        (
            Method::Post,
            &format!("{MR}/notes"),
            json(
                201,
                r#"{"id":2,"body":"Thanks","author":{"username":"ada"},"created_at":"2026-12-02T09:00:00Z"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let one = &drafts()[..1];
    block_on(gitlab.submit_review("t", "ada/engine", 7, "abc7", None, "Thanks", one)).unwrap();
    assert_eq!(body(&client.requests()[5].body)["body"], "Name this");
    assert!(client.finished());
}

#[test]
fn a_failed_gitlab_review_takes_back_the_draft_notes_it_made() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("19.10.1"),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(5, "Name this"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            json(400, r#"{"message":"Note can't be blank"}"#),
        ),
        (
            Method::Delete,
            &format!("{MR}/draft_notes/5"),
            json(204, ""),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let error = block_on(gitlab.submit_review("t", "ada/engine", 7, "abc7", None, "", &drafts()))
        .unwrap_err();
    assert_eq!(error.to_string(), "Note can't be blank");
    assert!(client.finished());
}

#[test]
fn a_gitlab_review_that_cant_be_published_takes_back_its_draft_notes() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("19.7.2"),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            draft_note(5, "Name this"),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes/bulk_publish"),
            json(500, r#"{"message":"500 Internal Server Error"}"#),
        ),
        (
            Method::Delete,
            &format!("{MR}/draft_notes/5"),
            json(204, ""),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let one = &drafts()[..1];
    block_on(gitlab.submit_review("t", "ada/engine", 7, "abc7", None, "", one)).unwrap_err();
    assert!(client.finished());
}

/// One draft note this account left pending in the browser.
fn pending_draft() -> (Method, String, Response) {
    (
        Method::Get,
        format!("{MR}/draft_notes?per_page=1"),
        json(200, r#"[{"id":90,"note":"Left in the browser"}]"#),
    )
}

#[test]
fn an_older_gitlab_with_other_pending_drafts_gets_each_comment_on_its_own() {
    // Before 19.7 `bulk_publish` ignores `ids` and would publish the draft
    // left in the browser too, so no draft notes are made.
    let (method, pending_url, pending) = pending_draft();
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            version("19.6.3-ee"),
        ),
        (method, &pending_url, pending),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/discussions"),
            json(
                201,
                r#"{"id":"d1","notes":[{"body":"Name this","system":false,"author":{"username":"ada"},"created_at":"2026-12-02T09:00:00Z"}]}"#,
            ),
        ),
        (
            Method::Post,
            &format!("{MR}/approve"),
            json(201, r#"{"id":1}"#),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let one = &drafts()[..1];
    block_on(gitlab.submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::Approve),
        "",
        one,
    ))
    .unwrap();
    assert!(client.finished());
}

#[test]
fn an_older_gitlab_with_other_pending_drafts_doesnt_request_changes() {
    for with_comments in [true, false] {
        let (method, pending_url, pending) = pending_draft();
        let client = Recorded::new(vec![
            (
                Method::Get,
                "https://gitlab.com/api/v4/version",
                version("19.2.0-ee"),
            ),
            (method, &pending_url, pending),
        ]);
        let gitlab = GitLab::new(&client);
        let error = if with_comments {
            block_on(gitlab.submit_review(
                "t",
                "ada/engine",
                7,
                "abc7",
                Some(Verdict::RequestChanges),
                "A few things",
                &drafts(),
            ))
        } else {
            block_on(gitlab.review(
                "t",
                "ada/engine",
                7,
                Verdict::RequestChanges,
                "A few things",
            ))
        }
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "You have pending review comments on this merge request, and GitLab before 19.7 would publish them with the request for changes. Submit or discard them on GitLab first."
        );
        assert!(client.finished());
    }
}

/// Bitbucket has no review to hold line comments: they go one at a time,
/// then the verdict.
#[test]
fn a_review_sent_in_parts_says_how_far_it_got() {
    use bonsai_providers::{Bitbucket, Error};

    let comments = "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/7/comments";
    let sent = json(
        201,
        r#"{"id":1,"content":{"raw":"Name this"},"user":{"nickname":"ada"},"created_on":"2026-12-01T09:00:00Z","inline":{"path":"src/sync.rs","to":3}}"#,
    );
    // The first comment is posted; the second is refused.
    let client = Recorded::new(vec![
        (Method::Post, comments, sent.clone()),
        (
            Method::Post,
            comments,
            json(400, r#"{"error":{"message":"Line 7 is not in the diff."}}"#),
        ),
    ]);
    let error = block_on(Bitbucket::new(&client).submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::Approve),
        "",
        &drafts(),
    ))
    .unwrap_err();
    // Before, only why: the review was kept whole, and sending it again
    // posted the first comment a second time.
    let Error::PartlySent { sent: count, error } = error else {
        panic!("{error:?}");
    };
    assert_eq!(count, 1);
    assert_eq!(*error, Error::Rejected("Line 7 is not in the diff.".into()));
    assert!(client.finished());

    // Both comments posted, the approval refused: both are said to be.
    let client = Recorded::new(vec![
        (Method::Post, comments, sent.clone()),
        (Method::Post, comments, sent.clone()),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/7/approve",
            json(
                400,
                r#"{"error":{"message":"You already approved this pull request."}}"#,
            ),
        ),
    ]);
    let error = block_on(Bitbucket::new(&client).submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        Some(Verdict::Approve),
        "",
        &drafts(),
    ))
    .unwrap_err();
    assert!(
        matches!(error, Error::PartlySent { sent: 2, .. }),
        "{error:?}"
    );

    // Nothing posted: the error as it is.
    let client = Recorded::new(vec![(
        Method::Post,
        comments,
        json(400, r#"{"error":{"message":"Line 3 is not in the diff."}}"#),
    )]);
    let error = block_on(Bitbucket::new(&client).submit_review(
        "t",
        "ada/engine",
        7,
        "abc7",
        None,
        "",
        &drafts(),
    ))
    .unwrap_err();
    assert_eq!(error, Error::Rejected("Line 3 is not in the diff.".into()));
}
