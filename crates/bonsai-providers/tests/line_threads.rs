//! Threads of comments on the lines of a pull request's diff, where each
//! host's shape hid some: review threads past GitHub's first hundred,
//! comments past Bitbucket's first page, Azure DevOps's newest, and
//! Gitea's conversations, which its API never names.

mod recorded;

use bonsai_providers::{AzureDevOps, Bitbucket, FileChange, GitHub, Gitea, Method, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json};

const GRAPHQL: &str = "https://api.github.com/graphql";

fn github_comment(id: u64) -> String {
    format!(
        r#"{{"id":{id},"path":"src/a.rs","line":{id},"side":"RIGHT","user":{{"login":"grace"}},"body":"Comment {id}","created_at":"2026-11-12T09:00:00Z"}}"#
    )
}

/// A page of GitHub's review threads: `ids` are the threads' first
/// comments, each resolved, and `next` the cursor of the page after.
fn github_threads(ids: std::ops::RangeInclusive<u64>, next: Option<&str>) -> String {
    let nodes: Vec<String> = ids
        .map(|id| {
            format!(
                r#"{{"id":"T_{id}","isResolved":true,"comments":{{"nodes":[{{"databaseId":{id}}}]}}}}"#
            )
        })
        .collect();
    let page = match next {
        Some(cursor) => format!(r#"{{"hasNextPage":true,"endCursor":"{cursor}"}}"#),
        None => r#"{"hasNextPage":false,"endCursor":null}"#.to_owned(),
    };
    format!(
        r#"{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"pageInfo":{page},"nodes":[{}]}}}}}}}}}}"#,
        nodes.join(",")
    )
}

fn sent(client: &Recorded, at: usize) -> serde_json::Value {
    serde_json::from_slice(&client.requests()[at].body).unwrap()
}

/// GitHub lists a hundred review threads at a time. Before, only the
/// first hundred were asked for: a resolved thread past them showed as
/// open, and couldn't be resolved or reopened at all.
#[test]
fn github_reads_review_threads_past_the_first_hundred() {
    let comments = format!("[{},{}]", github_comment(1), github_comment(150));
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/comments?per_page=100",
            json(200, &comments),
        ),
        (
            Method::Post,
            GRAPHQL,
            json(200, &github_threads(1..=100, Some("cursor100"))),
        ),
        (
            Method::Post,
            GRAPHQL,
            json(200, &github_threads(101..=150, None)),
        ),
        // To reopen thread 150: found on the second page, then changed.
        (
            Method::Post,
            GRAPHQL,
            json(200, &github_threads(1..=100, Some("cursor100"))),
        ),
        (
            Method::Post,
            GRAPHQL,
            json(200, &github_threads(101..=150, None)),
        ),
        (
            Method::Post,
            GRAPHQL,
            json(
                200,
                r#"{"data":{"unresolveReviewThread":{"thread":{"id":"T_150"}}}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let lines = block_on(github.line_comments("t", "ada/engine", 7)).unwrap();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].resolved);
    assert!(lines[1].resolved, "thread 150 is on the second page");
    // The second page is asked for from where the first ended.
    assert_eq!(
        sent(&client, 1)["variables"]["after"],
        serde_json::Value::Null
    );
    assert_eq!(sent(&client, 2)["variables"]["after"], "cursor100");

    block_on(github.set_thread_resolved("t", "ada/engine", 7, "150", false)).unwrap();
    assert_eq!(sent(&client, 5)["variables"]["id"], "T_150");
    assert!(client.finished());
}

fn bitbucket_comment(id: u64, extra: &str) -> String {
    format!(
        r#"{{"id":{id},"user":{{"display_name":"Grace","nickname":"grace"}},"content":{{"raw":"Comment {id}"}},"deleted":false,"created_on":"2026-11-12T09:00:00Z"{extra}}}"#
    )
}

/// Bitbucket lists a pull request's comments, the conversation's and the
/// diff's together, a page at a time. Before, only the first page was
/// read: on a long pull request the newest comments, and with them a
/// line comment just written, were missing once it was read again.
#[test]
fn bitbucket_reads_comments_past_the_first_page() {
    let repo = "https://api.bitbucket.org/2.0/repositories/analytical/engine";
    let first = format!("{repo}/pullrequests/12/comments?pagelen=100&sort=created_on");
    let second = format!("{repo}/pullrequests/12/comments?pagelen=100&sort=created_on&page=2");
    let inline = r#","inline":{"path":"src/a.rs","to":3,"from":null}"#;
    let page_one = format!(
        r#"{{"pagelen":100,"values":[{},{}],"next":"{second}"}}"#,
        bitbucket_comment(1, ""),
        bitbucket_comment(2, inline)
    );
    let page_two = format!(
        r#"{{"pagelen":100,"values":[{},{},{}]}}"#,
        // A reply to the thread on the first page.
        bitbucket_comment(
            3,
            r#","parent":{"id":2},"inline":{"path":"src/a.rs","to":3,"from":null}"#
        ),
        bitbucket_comment(4, inline),
        bitbucket_comment(5, "")
    );
    let client = Recorded::new(vec![
        (Method::Get, &first, json(200, &page_one)),
        (Method::Get, &second, json(200, &page_two)),
        (Method::Get, &first, json(200, &page_one)),
        (Method::Get, &second, json(200, &page_two)),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let lines = block_on(bitbucket.line_comments("t", "analytical/engine", 12)).unwrap();
    let shown: Vec<(&str, &str)> = lines
        .iter()
        .map(|c| (c.thread.as_str(), c.comment.body.as_str()))
        .collect();
    assert_eq!(
        shown,
        [("2", "Comment 2"), ("2", "Comment 3"), ("4", "Comment 4")]
    );
    let comments = block_on(bitbucket.comments(
        "t",
        "analytical/engine",
        bonsai_providers::ItemKind::PullRequest,
        12,
    ))
    .unwrap();
    let bodies: Vec<&str> = comments.iter().map(|c| c.body.as_str()).collect();
    assert_eq!(bodies, ["Comment 1", "Comment 5"]);
    assert!(client.finished());
}

/// A page link that leaves Bitbucket's API isn't followed: the token
/// would go with it.
#[test]
fn bitbucket_follows_comment_pages_only_on_its_api() {
    let repo = "https://api.bitbucket.org/2.0/repositories/analytical/engine";
    let first = format!("{repo}/pullrequests/12/comments?pagelen=100&sort=created_on");
    let page = format!(
        r#"{{"values":[{}],"next":"https://example.com/2.0/more"}}"#,
        bitbucket_comment(2, r#","inline":{"path":"src/a.rs","to":3}"#)
    );
    let client = Recorded::new(vec![(Method::Get, &first, json(200, &page))]);
    let lines =
        block_on(Bitbucket::new(&client).line_comments("t", "analytical/engine", 12)).unwrap();
    assert_eq!(lines.len(), 1);
    assert!(client.finished());
}

/// Azure DevOps answers with every thread at once. Before, the line
/// comments were cut to the oldest hundred: on a long pull request a
/// comment just written was gone once it was read again.
#[test]
fn azure_devops_keeps_the_newest_line_comments() {
    let threads: Vec<String> = (1..=120u32)
        .map(|id| {
            format!(
                r#"{{"id":{id},"publishedDate":"2026-11-02T10:00:00Z","comments":[{{"id":1,"parentCommentId":0,"author":{{"displayName":"Ada","uniqueName":"ada@fabrikam.com"}},"content":"Comment {id}","publishedDate":"2026-11-{:02}T10:{:02}:00Z","commentType":"text"}}],"status":"active","threadContext":{{"filePath":"/src/a.rs","rightFileStart":{{"line":{id},"offset":1}},"rightFileEnd":{{"line":{id},"offset":1}}}},"isDeleted":false}}"#,
                1 + id / 60,
                id % 60
            )
        })
        .collect();
    let body = format!(r#"{{"value":[{}],"count":120}}"#, threads.join(","));
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber/_apis/git/repositories/app/pullRequests/22/iterations?api-version=7.1",
            json(200, r#"{"value":[{"id":1}],"count":1}"#),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber/_apis/git/repositories/app/pullRequests/22/threads?$iteration=1&$baseIteration=0&api-version=7.1",
            json(200, &body),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let lines = block_on(azure.line_comments("pat", "fabrikam/Fiber/app", 22)).unwrap();
    assert_eq!(lines.len(), 120);
    assert_eq!(lines[0].comment.body, "Comment 1", "oldest first");
    assert_eq!(lines[119].comment.body, "Comment 120");
    assert!(client.finished());
}

/// The same of the conversation: its newest comments are the ones that
/// matter, and were the ones cut.
#[test]
fn azure_devops_keeps_the_newest_conversation_comments() {
    let threads: Vec<String> = (1..=120u32)
        .map(|id| {
            format!(
                r#"{{"id":{id},"publishedDate":"2026-11-02T10:00:00Z","comments":[{{"id":1,"parentCommentId":0,"author":{{"displayName":"Ada","uniqueName":"ada@fabrikam.com"}},"content":"Comment {id}","publishedDate":"2026-11-{:02}T10:{:02}:00Z","commentType":"text"}}],"status":"active","isDeleted":false}}"#,
                1 + id / 60,
                id % 60
            )
        })
        .collect();
    let body = format!(r#"{{"value":[{}],"count":120}}"#, threads.join(","));
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/Fiber/_apis/git/repositories/app/pullRequests/22/threads?api-version=7.1",
        json(200, &body),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let comments = block_on(azure.comments(
        "pat",
        "fabrikam/Fiber/app",
        bonsai_providers::ItemKind::PullRequest,
        22,
    ))
    .unwrap();
    assert_eq!(comments.len(), 120);
    assert_eq!(comments[119].body, "Comment 120");
}

/// Gitea's API names no thread, and has `resolver` on a comment once its
/// conversation is resolved. On its website, a reply joins the review of
/// the comment it answers, on the same line: those are one conversation.
/// Before, every comment stood alone and none was ever resolved.
#[test]
fn gitea_reads_a_reviews_comments_on_one_line_as_one_conversation() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let comment = |id: u64, review: u64, line: u32, who: &str, at: u32, resolver: &str| {
        format!(
            r#"{{"id":{id},"body":"Comment {id}","user":{{"id":1,"login":"{who}"}},"resolver":{resolver},"path":"src/a.rs","commit_id":"abc1","original_commit_id":"abc1","position":{line},"original_position":0,"pull_request_review_id":{review},"created_at":"2026-11-13T09:{at:02}:00Z","updated_at":"2026-11-13T09:{at:02}:00Z"}}"#
        )
    };
    let resolver = r#"{"id":2,"login":"linus"}"#;
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/pulls/1/reviews?limit=50"),
            json(
                200,
                r#"[{"id":7,"state":"COMMENT","comments_count":3},{"id":8,"state":"COMMENT","comments_count":1},{"id":9,"state":"APPROVED","comments_count":0}]"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/pulls/1/reviews/7/comments"),
            json(
                200,
                &format!(
                    "[{},{},{}]",
                    // Grace asks on line 3, resolved by Linus; her other
                    // comment of the same review is on line 9.
                    comment(21, 7, 3, "grace", 0, resolver),
                    comment(22, 7, 9, "grace", 1, "null"),
                    // Ada's reply on the website joined the review.
                    comment(24, 7, 3, "ada", 5, resolver),
                ),
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/pulls/1/reviews/8/comments"),
            // Another review's comment on line 3 is its own conversation.
            json(200, &format!("[{}]", comment(23, 8, 3, "linus", 3, "null"))),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(!gitea.can_reply_to_threads());
    assert!(!gitea.can_resolve_threads());
    let lines = block_on(gitea.line_comments("t", "ada/engine", 1)).unwrap();
    let shown: Vec<(&str, &str, bool)> = lines
        .iter()
        .map(|c| (c.comment.body.as_str(), c.thread.as_str(), c.resolved))
        .collect();
    assert_eq!(
        shown,
        [
            ("Comment 21", "21", true),
            ("Comment 22", "22", false),
            ("Comment 23", "23", false),
            ("Comment 24", "21", true),
        ]
    );
    assert!(client.finished());
}

/// An older Gitea whose comments name no review: each stands alone, as
/// before.
#[test]
fn gitea_comments_that_name_no_review_stand_alone() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/pulls/1/reviews?limit=50"),
            json(200, r#"[{"id":7,"comments_count":2}]"#),
        ),
        (
            Method::Get,
            &format!("{repo}/pulls/1/reviews/7/comments"),
            json(
                200,
                r#"[{"id":21,"path":"a.rs","position":1,"original_position":0,"user":{"id":1,"login":"ada"},"body":"One","created_at":"2026-11-13T09:00:00Z"},{"id":22,"path":"a.rs","position":1,"original_position":0,"user":{"id":1,"login":"ada"},"body":"Two","created_at":"2026-11-13T09:01:00Z"}]"#,
            ),
        ),
    ]);
    let lines =
        block_on(Gitea::new(&client, "codeberg.org").line_comments("t", "ada/engine", 1)).unwrap();
    let threads: Vec<&str> = lines.iter().map(|c| c.thread.as_str()).collect();
    assert_eq!(threads, ["21", "22"]);
    assert!(lines.iter().all(|c| !c.resolved));
}

/// Gitea's files list has no lines; they come from the pull request's
/// diff. A diff that wasn't answered fails the read, rather than every
/// file showing with no lines to comment on; one the host won't give
/// still lists the files.
#[test]
fn a_gitea_diff_that_wasnt_answered_fails_the_files_read() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let files = r#"[{"filename":"a.rs","status":"changed","additions":1,"deletions":1}]"#;
    let script = |diff| {
        Recorded::new(vec![
            (
                Method::Get,
                &format!("{repo}/pulls/1/files?limit=100"),
                json(200, files),
            ),
            (Method::Get, &format!("{repo}/pulls/1.diff"), diff),
        ])
    };
    let read = |client: &Recorded| {
        block_on(Gitea::new(client, "codeberg.org").changed_files("t", "ada/engine", 1))
    };
    let error = read(&script(json(502, ""))).unwrap_err();
    assert!(error.is_no_answer(), "{error:?}");
    let listed = read(&script(json(404, r#"{"message":"not found"}"#))).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].change, FileChange::Modified);
    assert_eq!(listed[0].patch, None);
    let read_whole = read(&script(json(
        200,
        "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
    )))
    .unwrap();
    assert_eq!(
        read_whole[0].patch.as_deref(),
        Some("@@ -1 +1 @@\n-old\n+new")
    );
}
