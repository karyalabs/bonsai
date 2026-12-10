//! Comments on several lines of a pull request's diff, against responses
//! shaped like the documented ones.
//!
//! The diff they comment on:
//!
//! ```text
//! @@ -10,4 +10,5 @@
//!  keep          old 10, new 10
//! -gone          old 11          (sits before new 11)
//! +first                 new 11  (sits before old 12)
//! +second                new 12  (sits before old 12)
//!  keep          old 12, new 13
//! ```

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, DraftComment, GitHub, GitLab, Gitea, LineTarget, Method, Provider,
    RangeStart, Response,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn body(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap()
}

/// Lines 11 and 12 of the new file, both added.
fn added_lines() -> LineTarget {
    LineTarget {
        path: "src/sync.rs".into(),
        old_path: None,
        old_line: None,
        new_line: Some(12),
        start: Some(RangeStart {
            old_line: None,
            new_line: Some(11),
            start_position: (12, 11),
            end_position: (12, 12),
        }),
    }
}

/// From the removed line 11 to the added line 12.
fn across_sides() -> LineTarget {
    LineTarget {
        start: Some(RangeStart {
            old_line: Some(11),
            new_line: None,
            start_position: (11, 11),
            end_position: (12, 12),
        }),
        ..added_lines()
    }
}

#[test]
fn says_which_hosts_comment_on_ranges() {
    let client = Recorded::new(Vec::new());
    assert!(GitHub::new(&client).can_comment_on_line_ranges());
    assert!(GitLab::new(&client).can_comment_on_line_ranges());
    assert!(AzureDevOps::new(&client, "dev.azure.com").can_comment_on_line_ranges());
    assert!(Bitbucket::new(&client).can_comment_on_line_ranges());
    // Its API documents no range.
    assert!(!Gitea::new(&client, "codeberg.org").can_comment_on_line_ranges());
}

#[test]
fn github_comments_on_a_range_with_its_first_line_and_side() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/comments",
        json(
            201,
            r#"{"id":110,"path":"src/sync.rs","start_line":11,"original_start_line":11,"start_side":"LEFT","line":12,"original_line":12,"side":"RIGHT","user":{"login":"ada"},"body":"Merge these","created_at":"2026-12-01T09:00:00Z"}"#,
        ),
    )]);
    let comment = block_on(GitHub::new(&client).add_line_comment(
        "t",
        "ada/engine",
        7,
        "abc7",
        &across_sides(),
        "Merge these",
    ))
    .unwrap();
    assert_eq!(
        body(&client.requests()[0].body),
        serde_json::json!({
            "body": "Merge these",
            "commit_id": "abc7",
            "path": "src/sync.rs",
            "start_line": 11,
            "start_side": "LEFT",
            "line": 12,
            "side": "RIGHT",
        })
    );
    assert_eq!((comment.line, comment.old_line), (Some(12), None));
    assert_eq!(
        (comment.start_line, comment.old_start_line),
        (None, Some(11))
    );
    assert!(client.finished());
}

#[test]
fn github_sends_a_range_in_a_review() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/reviews",
        json(200, r#"{"id":1}"#),
    )]);
    let drafts = [DraftComment {
        target: added_lines(),
        body: "```suggestion\nboth\n```".into(),
    }];
    block_on(GitHub::new(&client).submit_review("t", "ada/engine", 7, "abc7", None, "", &drafts))
        .unwrap();
    assert_eq!(
        body(&client.requests()[0].body)["comments"][0],
        serde_json::json!({
            "path": "src/sync.rs",
            "start_line": 11,
            "start_side": "RIGHT",
            "line": 12,
            "side": "RIGHT",
            "body": "```suggestion\nboth\n```",
        })
    );
}

#[test]
fn github_keeps_a_range_that_ends_on_a_removed_line_on_the_old_side() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/pulls/7/reviews",
        json(200, r#"{"id":1}"#),
    )]);
    // From the unchanged line 10 to the removed line 11.
    let drafts = [DraftComment {
        target: LineTarget {
            path: "src/sync.rs".into(),
            old_path: None,
            old_line: Some(11),
            new_line: None,
            start: Some(RangeStart {
                old_line: Some(10),
                new_line: Some(10),
                start_position: (10, 10),
                end_position: (11, 11),
            }),
        },
        body: "Why drop this?".into(),
    }];
    block_on(GitHub::new(&client).submit_review("t", "ada/engine", 7, "abc7", None, "", &drafts))
        .unwrap();
    assert_eq!(
        body(&client.requests()[0].body)["comments"][0],
        serde_json::json!({
            "path": "src/sync.rs",
            "start_line": 10,
            "start_side": "LEFT",
            "line": 11,
            "side": "LEFT",
            "body": "Why drop this?",
        })
    );
}

#[test]
fn github_reads_ranges_on_either_side() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/comments?per_page=100",
            json(
                200,
                r#"[{"id":111,"path":"src/sync.rs","start_line":3,"start_side":"LEFT","line":6,"side":"LEFT","user":{"login":"grace"},"body":"Old range","created_at":"2026-12-01T09:00:00Z"},
                {"id":112,"path":"src/sync.rs","start_line":null,"start_side":null,"line":9,"side":"RIGHT","user":{"login":"grace"},"body":"One line","created_at":"2026-12-01T09:00:00Z"}]"#,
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
    let comments = block_on(GitHub::new(&client).line_comments("t", "ada/engine", 7)).unwrap();
    assert_eq!((comments[0].line, comments[0].old_line), (None, Some(6)));
    assert_eq!(
        (comments[0].start_line, comments[0].old_start_line),
        (None, Some(3))
    );
    assert_eq!(
        (comments[1].start_line, comments[1].old_start_line),
        (None, None)
    );
}

const MR: &str = "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/7";
const SHA: &str = "9d627543f891ee46464de6b29588350043b7d77e";

fn diff_refs() -> Response {
    json(
        200,
        r#"{"iid":7,"diff_refs":{"base_sha":"base1","start_sha":"start1","head_sha":"abc7"}}"#,
    )
}

#[test]
fn gitlab_names_a_ranges_ends_by_line_code() {
    let client = Recorded::new(vec![
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/discussions"),
            json(
                201,
                r#"{"id":"d9","notes":[{"id":41,"body":"Merge these","system":false,"author":{"username":"ada"},"created_at":"2026-12-01T09:00:00Z"}]}"#,
            ),
        ),
    ]);
    let comment = block_on(GitLab::new(&client).add_line_comment(
        "t",
        "ada/engine",
        7,
        "",
        &across_sides(),
        "Merge these",
    ))
    .unwrap();
    assert_eq!(
        body(&client.requests()[1].body)["position"],
        serde_json::json!({
            "position_type": "text",
            "base_sha": "base1",
            "start_sha": "start1",
            "head_sha": "abc7",
            "new_path": "src/sync.rs",
            "old_path": "src/sync.rs",
            "new_line": 12,
            "line_range": {
                "start": {"line_code": format!("{SHA}_11_11"), "type": "old", "old_line": 11},
                "end": {"line_code": format!("{SHA}_12_12"), "type": "new", "new_line": 12},
            },
        })
    );
    assert_eq!(comment.line, Some(12));
    assert_eq!(comment.old_start_line, Some(11));
    assert!(client.finished());
}

#[test]
fn gitlab_gives_unchanged_ends_no_type() {
    let client = Recorded::new(vec![
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/discussions"),
            json(
                201,
                r#"{"id":"d10","notes":[{"id":42,"body":"All of it","system":false,"author":{"username":"ada"},"created_at":"2026-12-01T09:00:00Z"}]}"#,
            ),
        ),
    ]);
    let target = LineTarget {
        old_line: Some(12),
        new_line: Some(13),
        start: Some(RangeStart {
            old_line: Some(10),
            new_line: Some(10),
            start_position: (10, 10),
            end_position: (12, 13),
        }),
        ..added_lines()
    };
    block_on(GitLab::new(&client).add_line_comment("t", "ada/engine", 7, "", &target, "All of it"))
        .unwrap();
    assert_eq!(
        body(&client.requests()[1].body)["position"]["line_range"],
        serde_json::json!({
            "start": {"line_code": format!("{SHA}_10_10"), "old_line": 10, "new_line": 10},
            "end": {"line_code": format!("{SHA}_12_13"), "old_line": 12, "new_line": 13},
        })
    );
}

#[test]
fn gitlab_reads_a_notes_line_range() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!("{MR}/discussions?per_page=100"),
        json(
            200,
            &format!(
                r#"[{{"id":"d11","notes":[{{"id":43,"body":"Range","system":false,"author":{{"username":"grace"}},"created_at":"2026-12-01T09:00:00Z",
                   "position":{{"base_sha":"base1","start_sha":"start1","head_sha":"abc7","old_path":"src/sync.rs","new_path":"src/sync.rs","position_type":"text","old_line":null,"new_line":12,
                   "line_range":{{"start":{{"line_code":"{SHA}_12_11","type":"new","old_line":null,"new_line":11}},"end":{{"line_code":"{SHA}_12_12","type":"new","old_line":null,"new_line":12}}}}}}}}]}},
                   {{"id":"d12","notes":[{{"id":44,"body":"One","system":false,"author":{{"username":"grace"}},"created_at":"2026-12-01T09:00:00Z",
                   "position":{{"old_path":"src/sync.rs","new_path":"src/sync.rs","old_line":null,"new_line":12,
                   "line_range":{{"start":{{"line_code":"{SHA}_12_12","type":"new","old_line":null,"new_line":12}},"end":{{"line_code":"{SHA}_12_12","type":"new","old_line":null,"new_line":12}}}}}}}}]}}]"#
            ),
        ),
    )]);
    let comments = block_on(GitLab::new(&client).line_comments("t", "ada/engine", 7)).unwrap();
    assert_eq!(comments[0].line, Some(12));
    assert_eq!(comments[0].start_line, Some(11));
    // A range of one line is a comment on that line.
    assert_eq!(comments[1].start_line, None);
}

#[test]
fn gitlab_sends_a_range_as_a_draft_note() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/version",
            json(200, r#"{"version":"19.7.0-ee","revision":"ceb07b24cb0"}"#),
        ),
        (Method::Get, MR, diff_refs()),
        (
            Method::Post,
            &format!("{MR}/draft_notes"),
            json(
                201,
                r#"{"id":5,"author_id":23,"merge_request_id":11,"note":"Both","position":null}"#,
            ),
        ),
        (
            Method::Post,
            &format!("{MR}/draft_notes/bulk_publish"),
            json(204, ""),
        ),
    ]);
    let drafts = [DraftComment {
        target: added_lines(),
        body: "Both".into(),
    }];
    block_on(GitLab::new(&client).submit_review("t", "ada/engine", 7, "abc7", None, "", &drafts))
        .unwrap();
    assert_eq!(
        body(&client.requests()[2].body)["position"]["line_range"],
        serde_json::json!({
            "start": {"line_code": format!("{SHA}_12_11"), "type": "new", "new_line": 11},
            "end": {"line_code": format!("{SHA}_12_12"), "type": "new", "new_line": 12},
        })
    );
    assert!(client.finished());
}

const AZURE_THREADS: &str = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22/threads?api-version=7.1";

const AZURE_ITERATIONS: &str = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22/iterations?api-version=7.1";

/// Pull request 22 as one from before Azure DevOps kept iterations, with
/// no diff for a new thread to name: what is sent is the thread's place.
fn azure_no_iterations() -> (Method, &'static str, Response) {
    (
        Method::Get,
        AZURE_ITERATIONS,
        json(200, r#"{"value":[],"count":0}"#),
    )
}

fn azure_thread(context: &str) -> Response {
    json(
        200,
        &format!(
            r#"{{"id":150,"publishedDate":"2026-12-01T10:00:00Z","comments":[{{"id":1,"parentCommentId":0,"author":{{"displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"}},"content":"Merge these","publishedDate":"2026-12-01T10:00:00Z","commentType":"text"}}],"status":"active","threadContext":{context},"isDeleted":false}}"#
        ),
    )
}

#[test]
fn azure_devops_spans_a_range_on_its_last_lines_side() {
    let client = Recorded::new(vec![
        azure_no_iterations(),
        (
            Method::Post,
            AZURE_THREADS,
            azure_thread(
                r#"{"filePath":"/src/sync.rs","rightFileStart":{"line":11,"offset":1},"rightFileEnd":{"line":12,"offset":1}}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    // The range starts on a removed line: on the right side it starts at
    // the new line after it.
    let comment = block_on(azure.add_line_comment(
        "pat",
        "fabrikam/Fiber Cloud/app",
        22,
        "abc",
        &across_sides(),
        "Merge these",
    ))
    .unwrap();
    assert_eq!(
        body(&client.requests()[1].body)["threadContext"],
        serde_json::json!({
            "filePath": "/src/sync.rs",
            "rightFileStart": {"line": 11, "offset": 1},
            "rightFileEnd": {"line": 12, "offset": 1},
        })
    );
    assert_eq!((comment.start_line, comment.line), (Some(11), Some(12)));
    assert!(client.finished());
}

#[test]
fn azure_devops_reads_a_range_of_removed_lines() {
    let client = Recorded::new(vec![
        azure_no_iterations(),
        (
            Method::Post,
            AZURE_THREADS,
            azure_thread(
                r#"{"filePath":"/src/sync.rs","leftFileStart":{"line":3,"offset":1},"leftFileEnd":{"line":5,"offset":1}}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let target = LineTarget {
        path: "src/sync.rs".into(),
        old_path: None,
        old_line: Some(5),
        new_line: None,
        start: Some(RangeStart {
            old_line: Some(3),
            new_line: None,
            start_position: (3, 4),
            end_position: (5, 4),
        }),
    };
    let comment = block_on(azure.add_line_comment(
        "pat",
        "fabrikam/Fiber Cloud/app",
        22,
        "abc",
        &target,
        "Merge these",
    ))
    .unwrap();
    let sent = body(&client.requests()[1].body);
    assert_eq!(sent["threadContext"]["leftFileStart"]["line"], 3);
    assert_eq!(sent["threadContext"]["leftFileEnd"]["line"], 5);
    assert_eq!(
        (comment.old_start_line, comment.old_line),
        (Some(3), Some(5))
    );
    assert_eq!((comment.start_line, comment.line), (None, None));
}

const BITBUCKET_COMMENTS: &str =
    "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments";

/// An inline comment as Bitbucket answers with one, at `inline`.
fn bitbucket_comment(id: u64, inline: &str) -> String {
    format!(
        r#"{{"id":{id},"user":{{"display_name":"Ada Lovelace","nickname":"ada"}},"content":{{"raw":"Merge these"}},"deleted":false,"created_on":"2026-12-01T10:00:00.000000+00:00","inline":{inline}}}"#
    )
}

#[test]
fn bitbucket_sends_a_range_as_one_comment_with_its_first_line() {
    let client = Recorded::new(vec![(
        Method::Post,
        BITBUCKET_COMMENTS,
        json(
            201,
            &bitbucket_comment(
                7,
                r#"{"path":"src/sync.rs","from":null,"to":12,"start_from":null,"start_to":11}"#,
            ),
        ),
    )]);
    let comment = block_on(Bitbucket::new(&client).add_line_comment(
        "t",
        "analytical/engine",
        12,
        "abc",
        &added_lines(),
        "Merge these",
    ))
    .unwrap();
    // One comment, which ends at `to` and starts at `start_to`.
    assert_eq!(client.requests().len(), 1);
    assert_eq!(
        body(&client.requests()[0].body),
        serde_json::json!({
            "content": {"raw": "Merge these"},
            "inline": {"path": "src/sync.rs", "to": 12, "start_to": 11},
        })
    );
    assert_eq!((comment.start_line, comment.line), (Some(11), Some(12)));
    assert_eq!((comment.old_start_line, comment.old_line), (None, None));
    assert!(client.finished());
}

#[test]
fn bitbucket_keeps_a_range_on_its_last_lines_side() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            BITBUCKET_COMMENTS,
            json(
                201,
                &bitbucket_comment(
                    7,
                    r#"{"path":"src/sync.rs","from":null,"to":12,"start_from":null,"start_to":11}"#,
                ),
            ),
        ),
        (
            Method::Post,
            BITBUCKET_COMMENTS,
            json(
                201,
                &bitbucket_comment(
                    8,
                    r#"{"path":"src/sync.rs","from":5,"to":null,"start_from":3,"start_to":null}"#,
                ),
            ),
        ),
        (
            Method::Post,
            BITBUCKET_COMMENTS,
            // An answer that doesn't say where the comment is.
            json(201, &bitbucket_comment(9, "null")),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let send = |target: &LineTarget| {
        block_on(bitbucket.add_line_comment(
            "t",
            "analytical/engine",
            12,
            "abc",
            target,
            "Merge these",
        ))
        .unwrap()
    };
    // The range starts on a removed line: in the new file it starts at
    // the line after it.
    let comment = send(&across_sides());
    assert_eq!(
        body(&client.requests()[0].body)["inline"],
        serde_json::json!({"path": "src/sync.rs", "to": 12, "start_to": 11})
    );
    assert_eq!((comment.start_line, comment.line), (Some(11), Some(12)));
    // Removed lines alone: all in the old file.
    let removed = LineTarget {
        path: "src/sync.rs".into(),
        old_path: None,
        old_line: Some(5),
        new_line: None,
        start: Some(RangeStart {
            old_line: Some(3),
            new_line: None,
            start_position: (3, 4),
            end_position: (5, 4),
        }),
    };
    let comment = send(&removed);
    assert_eq!(
        body(&client.requests()[1].body)["inline"],
        serde_json::json!({"path": "src/sync.rs", "from": 5, "start_from": 3})
    );
    assert_eq!(
        (comment.old_start_line, comment.old_line),
        (Some(3), Some(5))
    );
    assert_eq!((comment.start_line, comment.line), (None, None));
    // Where the answer doesn't say, the range is as it was sent.
    let comment = send(&added_lines());
    assert_eq!((comment.start_line, comment.line), (Some(11), Some(12)));
    assert!(client.finished());
}

#[test]
fn bitbucket_sends_one_line_with_no_start() {
    let client = Recorded::new(vec![(
        Method::Post,
        BITBUCKET_COMMENTS,
        json(
            201,
            &bitbucket_comment(
                7,
                r#"{"path":"src/sync.rs","from":null,"to":12,"start_from":null,"start_to":null}"#,
            ),
        ),
    )]);
    let target = LineTarget {
        start: None,
        ..added_lines()
    };
    let comment = block_on(Bitbucket::new(&client).add_line_comment(
        "t",
        "analytical/engine",
        12,
        "abc",
        &target,
        "Merge these",
    ))
    .unwrap();
    assert_eq!(
        body(&client.requests()[0].body)["inline"],
        serde_json::json!({"path": "src/sync.rs", "to": 12})
    );
    assert_eq!((comment.start_line, comment.line), (None, Some(12)));
}

#[test]
fn bitbucket_reads_ranges_on_either_side() {
    let comments = [
        bitbucket_comment(
            1,
            r#"{"path":"src/sync.rs","from":null,"to":12,"start_from":null,"start_to":11}"#,
        ),
        bitbucket_comment(
            2,
            r#"{"path":"src/sync.rs","from":5,"to":null,"start_from":3,"start_to":null}"#,
        ),
        // On one line: no start, or (as an unchanged line has both of
        // its numbers) none that differs.
        bitbucket_comment(3, r#"{"path":"src/sync.rs","from":null,"to":12}"#),
        bitbucket_comment(
            4,
            r#"{"path":"src/sync.rs","from":10,"to":10,"start_from":null,"start_to":null}"#,
        ),
        // From a removed line to an added one.
        bitbucket_comment(
            5,
            r#"{"path":"src/sync.rs","from":null,"to":12,"start_from":11,"start_to":null}"#,
        ),
    ];
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments?pagelen=100&sort=created_on",
        json(200, &format!(r#"{{"values":[{}]}}"#, comments.join(","))),
    )]);
    let read =
        block_on(Bitbucket::new(&client).line_comments("t", "analytical/engine", 12)).unwrap();
    let places: Vec<_> = read
        .iter()
        .map(|c| (c.start_line, c.line, c.old_start_line, c.old_line))
        .collect();
    assert_eq!(
        places,
        [
            (Some(11), Some(12), None, None),
            (None, None, Some(3), Some(5)),
            (None, Some(12), None, None),
            (None, Some(10), None, None),
            (None, Some(12), Some(11), None),
        ]
    );
    assert!(client.finished());
}

/// Shapes Bitbucket isn't known to send, but could: each still reads as
/// the range it is. Before, a start in the new file that is the comment's
/// own line hid the start the old file had, and a comment that ends on a
/// removed line took its start from the other side though it had one on
/// its own.
#[test]
fn bitbucket_keeps_the_range_of_an_unusual_start() {
    let comments = [
        // Ends on an added line, which `start_to` names again: the start
        // is the removed line.
        bitbucket_comment(
            1,
            r#"{"path":"src/sync.rs","from":null,"to":12,"start_from":9,"start_to":12}"#,
        ),
        // The same, with the end's own number in the old file.
        bitbucket_comment(
            2,
            r#"{"path":"src/sync.rs","from":11,"to":12,"start_from":9,"start_to":12}"#,
        ),
        // Ends on a removed line, with a start only in the new file.
        bitbucket_comment(
            3,
            r#"{"path":"src/sync.rs","from":5,"to":null,"start_from":null,"start_to":3}"#,
        ),
        // Ends on a removed line and starts on an unchanged one, which
        // has both numbers: the old file's, where the end is.
        bitbucket_comment(
            4,
            r#"{"path":"src/sync.rs","from":5,"to":null,"start_from":2,"start_to":3}"#,
        ),
        // The removed line again as the old file's start: the new
        // file's is the start.
        bitbucket_comment(
            5,
            r#"{"path":"src/sync.rs","from":5,"to":null,"start_from":5,"start_to":3}"#,
        ),
        // Both numbers of one unchanged line, twice: one line.
        bitbucket_comment(
            6,
            r#"{"path":"src/sync.rs","from":8,"to":10,"start_from":8,"start_to":10}"#,
        ),
        // Between two unchanged lines: the new file's.
        bitbucket_comment(
            7,
            r#"{"path":"src/sync.rs","from":8,"to":10,"start_from":6,"start_to":8}"#,
        ),
    ];
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/comments?pagelen=100&sort=created_on",
        json(200, &format!(r#"{{"values":[{}]}}"#, comments.join(","))),
    )]);
    let read =
        block_on(Bitbucket::new(&client).line_comments("t", "analytical/engine", 12)).unwrap();
    let places: Vec<_> = read
        .iter()
        .map(|c| (c.start_line, c.line, c.old_start_line, c.old_line))
        .collect();
    assert_eq!(
        places,
        [
            (None, Some(12), Some(9), None),
            (None, Some(12), Some(9), None),
            (Some(3), None, None, Some(5)),
            (None, None, Some(2), Some(5)),
            (Some(3), None, None, Some(5)),
            (None, Some(10), None, None),
            (Some(8), Some(10), None, None),
        ]
    );
    assert!(client.finished());
}
