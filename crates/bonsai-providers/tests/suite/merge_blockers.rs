//! Why a pull request can't be merged yet, against responses shaped like
//! each host's documented ones.

use crate::recorded::{Offline, Recorded, json};
use bonsai_providers::{
    AzureDevOps, Bitbucket, Bypass, ForkHead, GitHub, GitLab, Gitea, ItemState, MergeBlocker,
    MergeQueue, MergeReadiness, Method, Provider, QueueEntryState,
};
use futures::executor::block_on;

/// The GitLab project the merge requests are in, which has no merge
/// trains.
const PROJECT: &str = "https://gitlab.com/api/v4/projects/team%2Fengine";
const NO_TRAINS: &str =
    r#"{"id":3,"path_with_namespace":"team/engine","merge_trains_enabled":false}"#;

/// A GitHub pull request held back by a failing required check, one that
/// hasn't reported, a missing approval and an unresolved conversation.
const GITHUB_BLOCKED: &str = r#"{"data":{"repository":{"pullRequest":{
  "isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":"REVIEW_REQUIRED",
  "isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"baseRefName":"main",
  "baseRef":{"refUpdateRule":{"requiredApprovingReviewCount":1,"requiredStatusCheckContexts":["build","test","lint"],"requiresConversationResolution":true}},
  "reviewRequests":{"nodes":[{"requestedReviewer":{"__typename":"User","login":"grace"}},{"requestedReviewer":{"__typename":"Team","slug":"core"}}]},
  "latestOpinionatedReviews":{"nodes":[{"state":"COMMENTED","author":{"login":"linus"}}]},
  "reviewThreads":{"nodes":[{"isResolved":true},{"isResolved":false}]},
  "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
    {"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true},
    {"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE","isRequired":true},
    {"__typename":"CheckRun","name":"coverage","status":"COMPLETED","conclusion":"FAILURE","isRequired":false},
    {"__typename":"StatusContext","context":"ci/docs","state":"PENDING","isRequired":true}
  ]}}}}]}
}}}}"#;

#[test]
fn github_names_what_blocks_a_merge() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, GITHUB_BLOCKED),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100",
            json(
                200,
                r#"[{"type":"pull_request","ruleset_source_type":"Repository","ruleset_source":"ada/engine","ruleset_id":42,"parameters":{"required_approving_review_count":2,"dismiss_stale_reviews_on_push":true,"require_code_owner_review":false,"require_last_push_approval":false,"required_review_thread_resolution":false}},{"type":"deletion","ruleset_source_type":"Repository","ruleset_source":"ada/engine","ruleset_id":42}]"#,
            ),
        ),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness,
        MergeReadiness {
            blockers: vec![
                MergeBlocker::ChecksFailing(vec!["test".into()]),
                MergeBlocker::ChecksPending(vec!["ci/docs".into(), "lint".into()]),
                MergeBlocker::Approvals {
                    approved: 0,
                    required: Some(2),
                    requested: vec!["grace".into(), "core".into()],
                },
                MergeBlocker::UnresolvedConversations(Some(1)),
            ],
            merge_queue: None,
            fork: None,
            bypass: None,
            state: None,
        }
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["variables"]["number"], 7);
    assert!(client.finished());
}

/// GitHub's answer about a pull request whose base branch wants every
/// conversation resolved, with one page of its review threads.
fn github_threads(resolved: &[bool], next: Option<&str>) -> String {
    let nodes: Vec<String> = resolved
        .iter()
        .map(|resolved| format!(r#"{{"isResolved":{resolved}}}"#))
        .collect();
    let page = match next {
        Some(cursor) => format!(r#"{{"hasNextPage":true,"endCursor":"{cursor}"}}"#),
        None => r#"{"hasNextPage":false,"endCursor":null}"#.to_owned(),
    };
    format!(
        r#"{{"data":{{"repository":{{"pullRequest":{{"isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":null,"isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"baseRefName":"main","baseRef":{{"refUpdateRule":{{"requiredApprovingReviewCount":null,"requiredStatusCheckContexts":[],"requiresConversationResolution":true}}}},"reviewRequests":{{"nodes":[]}},"latestOpinionatedReviews":{{"nodes":[]}},"reviewThreads":{{"pageInfo":{page},"nodes":[{}]}},"commits":{{"nodes":[{{"commit":{{"statusCheckRollup":null}}}}]}}}}}}}}}}"#,
        nodes.join(",")
    )
}

/// A later page of them, as the query for more answers.
fn github_more_threads(resolved: &[bool], next: Option<&str>) -> String {
    let nodes: Vec<String> = resolved
        .iter()
        .map(|resolved| format!(r#"{{"isResolved":{resolved}}}"#))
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

const GITHUB_GRAPHQL: &str = "https://api.github.com/graphql";
const GITHUB_MAIN_RULES: &str =
    "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100";

/// GitHub answers with a hundred review threads at once: the unresolved
/// ones after them hold the merge back as much as any, and are counted.
#[test]
fn github_counts_unresolved_threads_past_the_first_hundred() {
    let mut first = vec![true; 100];
    first[40] = false;
    let mut second = vec![true; 100];
    second[0] = false;
    second[99] = false;
    let client = Recorded::new(vec![
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_threads(&first, Some("c100"))),
        ),
        (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_more_threads(&second, Some("c200"))),
        ),
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_more_threads(&[true, false], None)),
        ),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::UnresolvedConversations(Some(4))]
    );
    // Each later page is asked for from where the one before ended.
    let sent = |i: usize| -> serde_json::Value {
        serde_json::from_slice(&client.requests()[i].body).unwrap()
    };
    assert_eq!(sent(2)["variables"]["after"], "c100");
    assert_eq!(sent(3)["variables"]["after"], "c200");
    assert_eq!(sent(3)["variables"]["number"], 7);
    assert!(client.finished());
}

/// The only unresolved thread is the 101st: it still blocks the merge.
#[test]
fn github_finds_the_one_unresolved_thread_after_a_hundred_resolved() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_threads(&[true; 100], Some("c100"))),
        ),
        (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_more_threads(&[false], None)),
        ),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::UnresolvedConversations(Some(1))]
    );
    assert!(client.finished());
}

/// A pull request with more threads than are read: some are unresolved,
/// and how many isn't known, so no count is given.
#[test]
fn github_gives_no_count_of_threads_it_didnt_read_to_the_end() {
    let mut script = vec![
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_threads(&[false], Some("c"))),
        ),
        (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
    ];
    // Fifty more pages, each saying there are more.
    let more = github_more_threads(&[true], Some("c"));
    script.extend((0..50).map(|_| (Method::Post, GITHUB_GRAPHQL, json(200, &more))));
    let client = Recorded::new(script);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::UnresolvedConversations(None)]
    );
    assert!(client.finished());
}

/// The same when every thread that was read is resolved: the ones past
/// the last page asked for may not be. Before, the pull request then
/// read as having nothing unresolved, and nothing held the merge back.
#[test]
fn github_says_conversations_may_be_unresolved_past_the_last_page_read() {
    let mut script = vec![
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_threads(&[true; 100], Some("c"))),
        ),
        (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
    ];
    let more = github_more_threads(&[true; 100], Some("c"));
    script.extend((0..50).map(|_| (Method::Post, GITHUB_GRAPHQL, json(200, &more))));
    let client = Recorded::new(script);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::UnresolvedConversations(None)]
    );
    assert!(client.finished());
}

/// GitHub saying there are more threads is what says so, with or without
/// a cursor to read them from. Before, more with no cursor read as none:
/// the count was given as if it were of all of them, and with every
/// thread read resolved nothing held the merge back.
#[test]
fn github_takes_more_threads_without_a_cursor_as_unread() {
    for cursor in ["null", r#""""#] {
        let no_cursor = |answer: String| {
            answer.replace(
                r#"{"hasNextPage":true,"endCursor":"gone"}"#,
                &format!(r#"{{"hasNextPage":true,"endCursor":{cursor}}}"#),
            )
        };
        // On the first page: one unresolved thread, of how many isn't
        // known.
        let client = Recorded::new(vec![
            (
                Method::Post,
                GITHUB_GRAPHQL,
                json(
                    200,
                    &no_cursor(github_threads(&[false, true], Some("gone"))),
                ),
            ),
            (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
        ]);
        let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap();
        assert_eq!(
            readiness.blockers,
            vec![MergeBlocker::UnresolvedConversations(None)],
            "{cursor}"
        );
        assert!(client.finished());
        // On a later page, with every thread read resolved.
        let client = Recorded::new(vec![
            (
                Method::Post,
                GITHUB_GRAPHQL,
                json(200, &github_threads(&[true; 100], Some("c100"))),
            ),
            (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
            (
                Method::Post,
                GITHUB_GRAPHQL,
                json(200, &no_cursor(github_more_threads(&[true], Some("gone")))),
            ),
        ]);
        let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap();
        assert_eq!(
            readiness.blockers,
            vec![MergeBlocker::UnresolvedConversations(None)],
            "{cursor}"
        );
        assert!(client.finished());
    }
}

/// Where no rule asks for resolved conversations the count isn't shown,
/// so the threads past the first page aren't read for it.
#[test]
fn github_reads_no_more_threads_than_a_rule_needs() {
    let answer = github_threads(&[false; 100], Some("c100")).replace(
        r#""requiresConversationResolution":true"#,
        r#""requiresConversationResolution":false"#,
    );
    let client = Recorded::new(vec![
        (Method::Post, GITHUB_GRAPHQL, json(200, &answer)),
        (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert!(
        !readiness
            .blockers
            .iter()
            .any(|b| matches!(b, MergeBlocker::UnresolvedConversations(_))),
        "{:?}",
        readiness.blockers
    );
    assert!(client.finished());
}

/// A later page that wasn't answered hasn't said its threads are
/// resolved: the read fails, to be made again.
#[test]
fn github_fails_the_read_when_a_later_page_of_threads_isnt_answered() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            GITHUB_GRAPHQL,
            json(200, &github_threads(&[true; 100], Some("c100"))),
        ),
        (Method::Get, GITHUB_MAIN_RULES, json(200, "[]")),
        (Method::Post, GITHUB_GRAPHQL, crate::recorded::unreachable()),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7));
    assert!(readiness.is_err(), "{readiness:?}");
}

#[test]
fn github_reports_conflicts_changes_requested_and_a_merge_queue() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"isDraft":false,"mergeable":"CONFLICTING","mergeStateStatus":"DIRTY","reviewDecision":"CHANGES_REQUESTED","isMergeQueueEnabled":true,"isInMergeQueue":true,"mergeQueueEntry":{"position":3},"baseRefName":"release/2.0","baseRef":{"refUpdateRule":null},"reviewRequests":{"nodes":[]},"latestOpinionatedReviews":{"nodes":[{"state":"CHANGES_REQUESTED","author":{"login":"linus"}},{"state":"APPROVED","author":{"login":"grace"}}]},"reviewThreads":{"nodes":[{"isResolved":false}]},"commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}}}}}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/rules/branches/release/2.0?per_page=100",
            json(404, r#"{"message":"Not Found"}"#),
        ),
        // The queue's first entry, asked for by itself: it doesn't say.
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"mergeQueueEntry":null}}}}"#,
            ),
        ),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![
            MergeBlocker::Conflicts,
            MergeBlocker::ChangesRequested(vec!["linus".into()]),
        ]
    );
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: Some(3),
            ..MergeQueue::default()
        })
    );
    assert!(client.finished());
}

#[test]
fn github_says_when_a_branch_must_be_up_to_date_or_is_still_being_checked() {
    let pull = |state: &str, mergeable: &str| {
        format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{"isDraft":true,"mergeable":"{mergeable}","mergeStateStatus":"{state}","reviewDecision":null,"isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"baseRefName":"main","baseRef":null,"reviewRequests":{{"nodes":[]}},"latestOpinionatedReviews":{{"nodes":[]}},"reviewThreads":{{"nodes":[]}},"commits":{{"nodes":[]}}}}}}}}}}"#
        )
    };
    let behind = pull("BEHIND", "MERGEABLE");
    let unknown = pull("UNKNOWN", "UNKNOWN").replace("\"isDraft\":true", "\"isDraft\":false");
    // Blocked for someone who can only read is about their access, not a rule.
    let read_only = pull("BLOCKED", "MERGEABLE")
        .replace("\"isDraft\":true", "\"isDraft\":false")
        .replace(
            "\"pullRequest\"",
            "\"viewerPermission\":\"READ\",\"pullRequest\"",
        );
    let rules = "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100";
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &behind),
        ),
        (Method::Get, rules, json(200, "[]")),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &unknown),
        ),
        (Method::Get, rules, json(200, "[]")),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &read_only),
        ),
        (Method::Get, rules, json(200, "[]")),
    ]);
    let github = GitHub::new(&client);
    let readiness = block_on(github.merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::Draft, MergeBlocker::Behind]
    );
    let readiness = block_on(github.merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(readiness.blockers, vec![MergeBlocker::Checking]);
    let readiness = block_on(github.merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::Other(
            "You need write access to this repository to merge it.".into()
        )]
    );
    assert!(client.finished());
}

#[test]
fn github_says_when_the_viewer_may_merge_past_the_rules() {
    let admin = GITHUB_BLOCKED.replace(
        "\"isDraft\":false",
        "\"isDraft\":false,\"viewerCanMergeAsAdmin\":true",
    );
    // Clean for this viewer, though the rules read say otherwise: GitHub
    // works the merge state out for the one asking.
    let clean = GITHUB_BLOCKED.replace("\"BLOCKED\"", "\"CLEAN\"");
    let rules = "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100";
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &admin),
        ),
        (Method::Get, rules, json(200, "[]")),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &clean),
        ),
        (Method::Get, rules, json(200, "[]")),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, GITHUB_BLOCKED),
        ),
        (Method::Get, rules, json(200, "[]")),
    ]);
    let github = GitHub::new(&client);
    let read = || {
        block_on(github.merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap()
    };
    let admin = read();
    assert_eq!(admin.blockers.len(), 4, "the rules still show");
    assert_eq!(admin.bypass, Some(Bypass::Admin));
    assert_eq!(read().bypass, Some(Bypass::HostAllows));
    assert_eq!(read().bypass, None);
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("viewerCanMergeAsAdmin")
    );
    assert!(client.finished());
}

#[test]
fn gitlab_lets_a_mergeable_status_through_whatever_else_it_read() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let client = Recorded::new(vec![
        (
            Method::Get,
            mr,
            json(
                200,
                r#"{"iid":4,"draft":false,"has_conflicts":false,"blocking_discussions_resolved":false,"detailed_merge_status":"mergeable","reviewers":[]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{mr}/approvals"),
            json(200, r#"{"approved":true,"approved_by":[]}"#),
        ),
        (Method::Get, PROJECT, json(200, NO_TRAINS)),
    ]);
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::UnresolvedConversations(None)]
    );
    assert_eq!(readiness.bypass, Some(Bypass::HostAllows));
    assert!(client.finished());
}

#[test]
fn github_says_a_pull_request_is_queued_before_it_has_a_place() {
    // Queued, with no entry yet: still in the queue, not one to add.
    let answer = GITHUB_BLOCKED
        .replace(
            r#""isMergeQueueEnabled":false"#,
            r#""isMergeQueueEnabled":true"#,
        )
        .replace(r#""isInMergeQueue":false"#, r#""isInMergeQueue":true"#);
    assert_ne!(answer, GITHUB_BLOCKED);
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &answer),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100",
            json(404, r#"{"message":"Not Found"}"#),
        ),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: None,
            ..MergeQueue::default()
        })
    );
    assert!(client.finished());
}

#[test]
fn github_takes_a_pull_request_out_of_the_merge_queue() {
    let client = Recorded::new(vec![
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
                r#"{"data":{"dequeuePullRequest":{"mergeQueueEntry":{"position":1}}}}"#,
            ),
        ),
    ]);
    block_on(GitHub::new(&client).dequeue_pull_request("t", "ada/engine", 7)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("dequeuePullRequest(input: {id: $id})")
    );
    assert_eq!(sent["variables"], serde_json::json!({"id": "PR_7"}));
    assert!(client.finished());
    // A host with no merge queue says so.
    let client = Recorded::new(vec![]);
    let error =
        block_on(Gitea::new(&client, "codeberg.org").dequeue_pull_request("t", "ada/engine", 7))
            .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Gitea pull requests can't be taken out of a merge queue from Bonsai."
    );
}

#[test]
fn github_adds_a_pull_request_to_the_merge_queue() {
    let client = Recorded::new(vec![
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
                r#"{"data":{"enqueuePullRequest":{"mergeQueueEntry":{"position":1}}}}"#,
            ),
        ),
    ]);
    block_on(GitHub::new(&client).enqueue_pull_request("t", "ada/engine", 7, None)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("enqueuePullRequest")
    );
    assert_eq!(sent["variables"]["id"], "PR_7");
    assert!(client.finished());
}

#[test]
fn gitlab_reads_the_detailed_merge_status_and_approvals() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let client = Recorded::new(vec![
        (
            Method::Get,
            mr,
            json(
                200,
                r#"{"id":1,"iid":4,"title":"Speed up","state":"opened","draft":false,"has_conflicts":true,"blocking_discussions_resolved":false,"detailed_merge_status":"not_approved","merge_status":"cannot_be_merged","reviewers":[{"id":2,"username":"ryley","name":"Nico Cartwright"},{"id":1,"username":"root","name":"Administrator"}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{mr}/approvals"),
            json(
                200,
                r#"{"id":5,"iid":4,"project_id":1,"state":"opened","merge_status":"cannot_be_merged","approved":false,"approvals_required":2,"approvals_left":1,"approved_by":[{"user":{"id":1,"username":"root","name":"Administrator"},"approved_at":"2016-06-09T01:45:21.720Z"}],"user_has_approved":false,"user_can_approve":true}"#,
            ),
        ),
        (Method::Get, PROJECT, json(200, NO_TRAINS)),
    ]);
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![
            MergeBlocker::Conflicts,
            MergeBlocker::Approvals {
                approved: 1,
                required: Some(2),
                requested: vec!["ryley".into()],
            },
            MergeBlocker::UnresolvedConversations(None),
        ]
    );
    assert!(client.finished());
}

#[test]
fn gitlab_names_who_requested_changes() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let client = Recorded::new(vec![
        (
            Method::Get,
            mr,
            json(
                200,
                r#"{"iid":4,"draft":false,"has_conflicts":false,"blocking_discussions_resolved":true,"detailed_merge_status":"requested_changes","reviewers":[]}"#,
            ),
        ),
        // Community Edition answers with less.
        (
            Method::Get,
            &format!("{mr}/approvals"),
            json(
                200,
                r#"{"approved":false,"approved_by":[],"user_has_approved":false,"user_can_approve":true}"#,
            ),
        ),
        (Method::Get, PROJECT, json(200, NO_TRAINS)),
        (
            Method::Get,
            &format!("{mr}/reviewers"),
            json(
                200,
                r#"[{"user":{"id":1,"name":"John Doe1","username":"user1","state":"active"},"state":"requested_changes","created_at":"2022-07-27T17:03:27.684Z"},{"user":{"id":2,"name":"John Doe2","username":"user2","state":"active"},"state":"reviewed","created_at":"2022-07-27T17:03:27.684Z"}]"#,
            ),
        ),
    ]);
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![MergeBlocker::ChangesRequested(vec!["user1".into()])]
    );
    assert!(client.finished());
}

#[test]
fn gitea_reads_the_base_branchs_protection() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/pulls/7"),
            json(
                200,
                r#"{"id":70,"number":7,"title":"Speed up","state":"open","draft":false,"mergeable":true,"merged":false,"head":{"ref":"fast","sha":"abc123","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","sha":"def456"},"requested_reviewers":[{"id":3,"login":"grace"}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/branches/main"),
            json(
                200,
                r#"{"name":"main","commit":{"id":"def456"},"protected":true,"required_approvals":2,"enable_status_check":true,"status_check_contexts":["ci/*","lint"],"user_can_push":false,"user_can_merge":true,"effective_branch_protection_name":"main"}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/pulls/7/reviews?limit=50"),
            json(
                200,
                r#"[{"id":1,"user":{"id":2,"login":"linus"},"state":"APPROVED","official":false,"stale":false,"dismissed":false},{"id":2,"user":{"id":2,"login":"linus"},"state":"REQUEST_CHANGES","official":true,"stale":false,"dismissed":false},{"id":3,"user":{"id":4,"login":"ken"},"state":"APPROVED","official":true,"stale":false,"dismissed":false}]"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/commits/abc123/status"),
            json(
                200,
                r#"{"state":"failure","sha":"abc123","statuses":[{"id":1,"status":"failure","context":"ci/test","target_url":"https://ci.example.com/1"},{"id":2,"status":"success","context":"ci/build"}]}"#,
            ),
        ),
        // Whether a request for changes holds the merge is the rule's to say.
        (
            Method::Get,
            &format!("{repo}/branch_protections/main"),
            json(
                200,
                r#"{"rule_name":"main","block_on_rejected_reviews":true}"#,
            ),
        ),
    ]);
    let readiness =
        block_on(Gitea::new(&client, "codeberg.org").merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![
            MergeBlocker::ChecksFailing(vec!["ci/test".into()]),
            MergeBlocker::ChecksPending(vec!["lint".into()]),
            MergeBlocker::ChangesRequested(vec!["linus".into()]),
            MergeBlocker::Approvals {
                approved: 1,
                required: Some(2),
                requested: vec!["grace".into()],
            },
        ]
    );
    assert!(client.finished());
}

#[test]
fn gitea_doesnt_say_changes_requested_block_when_it_cant_read_the_rule() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/pulls/7"),
            json(
                200,
                r#"{"number":7,"draft":false,"mergeable":true,"head":{"ref":"fast","sha":"abc123"},"base":{"ref":"main"},"requested_reviewers":[]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/branches/main"),
            json(
                200,
                r#"{"name":"main","protected":true,"required_approvals":0,"enable_status_check":false,"status_check_contexts":[],"effective_branch_protection_name":"main"}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/pulls/7/reviews?limit=50"),
            json(
                200,
                r#"[{"id":2,"user":{"id":2,"login":"linus"},"state":"REQUEST_CHANGES","official":true,"dismissed":false}]"#,
            ),
        ),
        // Only a repository admin reads the rule.
        (
            Method::Get,
            &format!("{repo}/branch_protections/main"),
            json(404, r#"{"message":"not found"}"#),
        ),
    ]);
    let readiness =
        block_on(Gitea::new(&client, "codeberg.org").merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap();
    assert_eq!(readiness.blockers, Vec::new());
    assert!(client.finished());
}

#[test]
fn gitea_says_it_cant_merge_cleanly_without_reading_rules_it_cant_see() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/pulls/7"),
            json(
                200,
                r#"{"number":7,"draft":false,"mergeable":false,"head":{"ref":"fast","sha":"abc123"},"base":{"ref":"main"},"requested_reviewers":null}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{repo}/branches/main"),
            json(404, r#"{"message":"not found"}"#),
        ),
    ]);
    let readiness =
        block_on(Gitea::new(&client, "codeberg.org").merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap();
    // Gitea says the same while it checks, so one answer isn't taken
    // for a conflict.
    assert_eq!(readiness.blockers, vec![MergeBlocker::Checking]);
    assert!(client.finished());
}

#[test]
fn azure_devops_reads_policy_evaluations() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22?api-version=7.1",
            json(
                200,
                r#"{"repository":{"id":"3411ebc1","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"}},"pullRequestId":22,"status":"active","isDraft":false,"mergeStatus":"conflicts","sourceRefName":"refs/heads/fast","targetRefName":"refs/heads/main","reviewers":[{"vote":10,"displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},{"vote":0,"displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"},{"vote":-5,"displayName":"Grace Hopper","uniqueName":"grace@fabrikam.com","isRequired":true},{"vote":10,"displayName":"Alan Turing","uniqueName":"alan@fabrikam.com","isRequired":true},{"vote":0,"displayName":"[Fiber Cloud]\\Reviewers","isContainer":true}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/policy/evaluations?artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fa7573007%2F22&api-version=7.1-preview.1",
            json(
                200,
                r#"{"count":5,"value":[
                  {"evaluationId":"1","status":"rejected","configuration":{"id":18,"isEnabled":true,"isBlocking":true,"settings":{"minimumApproverCount":3,"creatorVoteCounts":false},"type":{"id":"fa4e907d-c16b-4a4c-9dfa-4906e5d171dd","displayName":"Minimum number of reviewers"}}},
                  {"evaluationId":"5","status":"rejected","configuration":{"id":22,"isEnabled":true,"isBlocking":true,"settings":{"requiredReviewerIds":["g"]},"type":{"id":"fd2167ab-b0be-447a-8ec8-39368250530e","displayName":"Required reviewers"}}},
                  {"evaluationId":"6","status":"rejected","configuration":{"id":23,"isEnabled":true,"isBlocking":true,"settings":{"requiredReviewerIds":["g"],"filenamePatterns":["/docs/*"]},"type":{"id":"fd2167ab-b0be-447a-8ec8-39368250530e","displayName":"Required reviewers"}}},
                  {"evaluationId":"2","status":"rejected","configuration":{"id":19,"isEnabled":true,"isBlocking":true,"settings":{"buildDefinitionId":5,"displayName":"CI build"},"type":{"id":"0609b952-1397-4640-95ec-e00a01b2c241","displayName":"Build"}}},
                  {"evaluationId":"3","status":"queued","configuration":{"id":20,"isEnabled":true,"isBlocking":true,"settings":{},"type":{"id":"40e92b44-2fe1-4dd6-b3d8-74a9c21d0c6e","displayName":"Work item linking"}}},
                  {"evaluationId":"4","status":"rejected","configuration":{"id":21,"isEnabled":true,"isBlocking":false,"settings":{},"type":{"id":"0609b952-1397-4640-95ec-e00a01b2c241","displayName":"Build"}}}
                ]}"#,
            ),
        ),
    ]);
    let readiness = block_on(
        AzureDevOps::new(&client, "dev.azure.com/fabrikam").merge_readiness(
            "t",
            "fabrikam/Fiber Cloud/app",
            22,
        ),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        readiness.blockers,
        vec![
            MergeBlocker::Conflicts,
            MergeBlocker::ChangesRequested(vec!["Grace Hopper".into()]),
            MergeBlocker::Approvals {
                approved: 2,
                required: Some(3),
                requested: vec!["Johnnie McLeod".into()],
            },
            MergeBlocker::Other("Waiting for required reviewers: Grace Hopper.".into()),
            MergeBlocker::Other("The Work item linking policy isn't met yet.".into()),
            MergeBlocker::ChecksFailing(vec!["CI build".into()]),
        ]
    );
    assert!(client.finished());
}

#[test]
fn github_says_where_a_forks_branch_is_and_whether_maintainers_may_push() {
    let pull = |cross: bool, can_modify: bool, head: &str| {
        format!(
            r#"{{"data":{{"repository":{{"viewerPermission":"WRITE","pullRequest":{{"isDraft":false,"isCrossRepository":{cross},"maintainerCanModify":{can_modify},"headRepository":{head},"mergeable":"CONFLICTING","mergeStateStatus":"DIRTY","reviewDecision":null,"isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"baseRefName":"main","baseRef":null,"reviewRequests":{{"nodes":[]}},"latestOpinionatedReviews":{{"nodes":[]}},"reviewThreads":{{"nodes":[]}},"commits":{{"nodes":[]}}}}}}}}}}"#
        )
    };
    let grace = r#"{"url":"https://github.com/grace/engine","sshUrl":"git@github.com:grace/engine.git","owner":{"login":"grace"}}"#;
    let same = r#"{"url":"https://github.com/ada/engine","sshUrl":"git@github.com:ada/engine.git","owner":{"login":"ada"}}"#;
    let rules = "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100";
    let graphql = "https://api.github.com/graphql";
    let client = Recorded::new(vec![
        (Method::Post, graphql, json(200, &pull(true, true, grace))),
        (Method::Get, rules, json(200, "[]")),
        (Method::Post, graphql, json(200, &pull(true, false, grace))),
        (Method::Get, rules, json(200, "[]")),
        (Method::Post, graphql, json(200, &pull(false, true, same))),
        (Method::Get, rules, json(200, "[]")),
        // The fork was deleted.
        (Method::Post, graphql, json(200, &pull(true, false, "null"))),
        (Method::Get, rules, json(200, "[]")),
    ]);
    let github = GitHub::new(&client);
    let fork = || {
        block_on(github.merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap()
            .fork
    };
    assert_eq!(
        fork(),
        Some(ForkHead {
            owner: "grace".into(),
            https_url: "https://github.com/grace/engine.git".into(),
            ssh_url: Some("git@github.com:grace/engine.git".into()),
            maintainers_can_push: Some(true),
        })
    );
    assert_eq!(fork().unwrap().maintainers_can_push, Some(false));
    assert_eq!(fork(), None);
    assert_eq!(fork(), None);
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    let query = sent["query"].as_str().unwrap();
    assert!(query.contains("maintainerCanModify headRepository { url sshUrl owner { login } }"));
    assert!(client.finished());
}

#[test]
fn gitlab_reads_where_a_forks_branch_is() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let client = Recorded::new(vec![
        (
            Method::Get,
            mr,
            json(
                200,
                r#"{"id":1,"iid":4,"state":"opened","draft":false,"has_conflicts":true,"detailed_merge_status":"conflict","source_project_id":9,"target_project_id":3,"source_branch":"fast","allow_collaboration":true,"allow_maintainer_to_push":true,"reviewers":[]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{mr}/approvals"),
            json(404, r#"{"message":"404 Not found"}"#),
        ),
        (Method::Get, PROJECT, json(200, NO_TRAINS)),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/9",
            json(
                200,
                r#"{"id":9,"name":"engine","path_with_namespace":"grace/labs/engine","ssh_url_to_repo":"git@gitlab.com:grace/labs/engine.git","http_url_to_repo":"https://gitlab.com/grace/labs/engine.git","namespace":{"id":5,"name":"labs","path":"labs","kind":"group","full_path":"grace/labs"}}"#,
            ),
        ),
    ]);
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(readiness.blockers, vec![MergeBlocker::Conflicts]);
    assert_eq!(
        readiness.fork,
        Some(ForkHead {
            owner: "grace/labs".into(),
            https_url: "https://gitlab.com/grace/labs/engine.git".into(),
            ssh_url: Some("git@gitlab.com:grace/labs/engine.git".into()),
            maintainers_can_push: Some(true),
        })
    );
    assert!(client.finished());
}

#[test]
fn gitea_reads_where_a_forks_branch_is() {
    let repo = "https://codeberg.org/api/v1/repos/ada/engine";
    let pull = |head_repo: &str, allow: &str| {
        format!(
            r#"{{"number":7,"draft":false,"mergeable":false,{allow}"head":{{"ref":"fast","sha":"abc123","repo_id":9,"repo":{head_repo}}},"base":{{"ref":"main","repo_id":3}},"requested_reviewers":null}}"#
        )
    };
    let grace = r#"{"id":9,"full_name":"grace/engine","clone_url":"https://codeberg.org/grace/engine.git","ssh_url":"git@codeberg.org:grace/engine.git","owner":{"id":2,"login":"grace"}}"#;
    let same = r#"{"id":3,"full_name":"Ada/Engine","clone_url":"https://codeberg.org/ada/engine.git","ssh_url":"git@codeberg.org:ada/engine.git","owner":{"id":1,"login":"ada"}}"#;
    let branch = format!("{repo}/branches/main");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{repo}/pulls/7"),
            json(200, &pull(grace, r#""allow_maintainer_edit":false,"#)),
        ),
        (
            Method::Get,
            &branch,
            json(404, r#"{"message":"not found"}"#),
        ),
        // An older Gitea doesn't say whether maintainers may push.
        (
            Method::Get,
            &format!("{repo}/pulls/7"),
            json(200, &pull(grace, "")),
        ),
        (
            Method::Get,
            &branch,
            json(404, r#"{"message":"not found"}"#),
        ),
        (
            Method::Get,
            &format!("{repo}/pulls/7"),
            json(200, &pull(same, r#""allow_maintainer_edit":true,"#)),
        ),
        (
            Method::Get,
            &branch,
            json(404, r#"{"message":"not found"}"#),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let fork = || {
        block_on(gitea.merge_readiness("t", "ada/engine", 7))
            .unwrap()
            .unwrap()
            .fork
    };
    assert_eq!(
        fork(),
        Some(ForkHead {
            owner: "grace".into(),
            https_url: "https://codeberg.org/grace/engine.git".into(),
            ssh_url: Some("git@codeberg.org:grace/engine.git".into()),
            maintainers_can_push: Some(false),
        })
    );
    assert_eq!(fork().unwrap().maintainers_can_push, None);
    assert_eq!(fork(), None);
    assert!(client.finished());
}

#[test]
fn hosts_bonsai_doesnt_ask_report_nothing() {
    let bitbucket = Bitbucket::new(Offline);
    assert_eq!(
        block_on(bitbucket.merge_readiness("t", "ada/engine", 7)).unwrap(),
        None
    );
    let error = block_on(bitbucket.enqueue_pull_request("t", "ada/engine", 7, None)).unwrap_err();
    assert!(error.to_string().contains("merge queue"), "{error}");
}

#[test]
fn github_says_what_the_queue_is_doing_with_a_pull_request_and_when_it_merges() {
    let answer = GITHUB_BLOCKED
        .replace(
            r#""isMergeQueueEnabled":false"#,
            r#""isMergeQueueEnabled":true"#,
        )
        .replace(r#""isInMergeQueue":false"#, r#""isInMergeQueue":true"#)
        .replace(
            r#""mergeQueueEntry":null"#,
            r#""mergeQueueEntry":{"position":2,"state":"AWAITING_CHECKS","estimatedTimeToMerge":540}"#,
        )
        .replace(r#""isDraft":false"#, r#""state":"OPEN","isDraft":false"#);
    let rules = || {
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100",
            json(404, r#"{"message":"Not Found"}"#),
        )
    };
    // The queue's first entry, asked for by itself, and what answers it.
    let first = |answer: bonsai_providers::Response| {
        (Method::Post, "https://api.github.com/graphql", answer)
    };
    let first_at = |position: u32| {
        json(
            200,
            &format!(
                r#"{{"data":{{"repository":{{"pullRequest":{{"mergeQueueEntry":{{"mergeQueue":{{"entries":{{"nodes":[{{"position":{position}}}]}}}}}}}}}}}}}}"#
            ),
        )
    };
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &answer),
        ),
        rules(),
        first(first_at(1)),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: Some(2),
            entry: Some(QueueEntryState::AwaitingChecks),
            estimated_seconds: Some(540),
            train: false,
        })
    );
    assert_eq!(readiness.state, Some(ItemState::Open));
    assert!(client.finished());
    // The query asks for them, and not for the queue's other entries:
    // a server without that field, or that fails on it, still answers
    // everything else about the merge.
    let requests = client.requests();
    let query = |n: usize| {
        let sent: serde_json::Value = serde_json::from_slice(&requests[n].body).unwrap();
        sent["query"].as_str().unwrap().to_owned()
    };
    assert!(
        query(0).contains("mergeQueueEntry { position state estimatedTimeToMerge }"),
        "{}",
        query(0)
    );
    assert!(!query(0).contains("mergeQueue {"), "{}", query(0));
    // The queue's first entry is asked for by itself, after.
    assert!(
        query(2).contains(
            "mergeQueueEntry { mergeQueue { entries(first: 1) { nodes { position } } } }"
        ),
        "{}",
        query(2)
    );
    // GitHub's schema doesn't say whether the queue's first entry is
    // numbered 0 or 1: the first entry tells, and the place shown counts
    // from 1 either way.
    let place = |position: u32, first: Option<bonsai_providers::Response>| {
        let answer = answer.replace(
            r#"{"position":2,"state":"AWAITING_CHECKS","estimatedTimeToMerge":540}"#,
            &format!(r#"{{"position":{position},"state":"QUEUED","estimatedTimeToMerge":null}}"#),
        );
        let mut script = vec![
            (
                Method::Post,
                "https://api.github.com/graphql",
                json(200, &answer),
            ),
            rules(),
        ];
        script.extend(first.map(|answer| (Method::Post, "https://api.github.com/graphql", answer)));
        let client = Recorded::new(script);
        let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
            .expect("what the queue's first entry answers never fails the read")
            .unwrap();
        assert!(client.finished());
        readiness.merge_queue.unwrap().position
    };
    // Counted from 0: the first entry is 0, so this one is the third.
    assert_eq!(place(2, Some(first_at(0))), Some(3));
    // The first of a queue counted from 0 is #1, not "#0 in line": its
    // own place says so, and nothing more is asked.
    assert_eq!(place(0, None), Some(1));
    // Counted from 1: as GitHub gives it.
    assert_eq!(place(2, Some(first_at(1))), Some(2));
    // A queue that doesn't say what it holds, a server that hasn't the
    // field or fails on it, one that can't be reached, a rate limit: the
    // rest of the answer stands, with the place as GitHub gives it.
    let entry = |queue: &str| {
        json(
            200,
            &format!(
                r#"{{"data":{{"repository":{{"pullRequest":{{"mergeQueueEntry":{queue}}}}}}}}}"#
            ),
        )
    };
    for answer in [
        entry("null"),
        entry(r#"{"mergeQueue":null}"#),
        entry(r#"{"mergeQueue":{"entries":null}}"#),
        entry(r#"{"mergeQueue":{"entries":{"nodes":[]}}}"#),
        entry(r#"{"mergeQueue":{"entries":{"nodes":[null]}}}"#),
        json(
            200,
            r#"{"errors":[{"message":"Field 'mergeQueue' doesn't exist on type 'MergeQueueEntry'"}]}"#,
        ),
        json(
            200,
            r#"{"data":null,"errors":[{"message":"Something went wrong while executing your query."}]}"#,
        ),
        json(500, ""),
        json(502, "<html>Bad gateway</html>"),
        json(403, r#"{"message":"API rate limit exceeded"}"#),
        json(200, "not json"),
        crate::recorded::unreachable(),
    ] {
        let status = answer.status;
        let body = String::from_utf8_lossy(&answer.body).into_owned();
        assert_eq!(place(2, Some(answer)), Some(2), "{status}: {body}");
    }
    // Merged by the queue since: out of it, and the answer says so. A
    // state GitHub adds later, or no estimate, is no trouble.
    let merged = answer
        .replace(r#""state":"OPEN""#, r#""state":"MERGED""#)
        .replace(r#""isInMergeQueue":true"#, r#""isInMergeQueue":false"#)
        .replace(
            r#"{"position":2,"state":"AWAITING_CHECKS","estimatedTimeToMerge":540}"#,
            "null",
        );
    let later = answer.replace(
        r#""state":"AWAITING_CHECKS","estimatedTimeToMerge":540"#,
        r#""state":"SOMETHING_NEW","estimatedTimeToMerge":null"#,
    );
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &merged),
        ),
        rules(),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &later),
        ),
        rules(),
        first(first_at(1)),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(readiness.state, Some(ItemState::Merged));
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue::default()),
        "merged: no longer queued"
    );
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: Some(2),
            ..MergeQueue::default()
        })
    );
}

#[test]
fn github_takes_an_overdue_estimate_as_none_to_go() {
    // An estimate GitHub has run past is below zero: before, it failed
    // the whole answer, and the merge box said nothing at all.
    let answer = GITHUB_BLOCKED
        .replace(
            r#""isMergeQueueEnabled":false"#,
            r#""isMergeQueueEnabled":true"#,
        )
        .replace(r#""isInMergeQueue":false"#, r#""isInMergeQueue":true"#)
        .replace(
            r#""mergeQueueEntry":null"#,
            r#""mergeQueueEntry":{"position":1,"state":"MERGEABLE","estimatedTimeToMerge":-42}"#,
        );
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, &answer),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100",
            json(404, r#"{"message":"Not Found"}"#),
        ),
        // The queue's first entry: this one.
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"mergeQueueEntry":{"mergeQueue":{"entries":{"nodes":[{"position":1}]}}}}}}}"#,
            ),
        ),
    ]);
    let readiness = block_on(GitHub::new(&client).merge_readiness("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: Some(1),
            entry: Some(QueueEntryState::Mergeable),
            estimated_seconds: Some(0),
            train: false,
        })
    );
}

/// A GitLab merge request that can merge, in a project with merge
/// trains.
fn gitlab_train_script<'a>(
    mr: &'a str,
    state: &str,
    rest: Vec<(Method, &'a str, bonsai_providers::Response)>,
) -> Vec<(Method, &'a str, bonsai_providers::Response)> {
    let approvals: &'static str =
        "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/approvals";
    let mut script = vec![
        (
            Method::Get,
            mr,
            json(
                200,
                &format!(
                    r#"{{"iid":4,"state":"{state}","draft":false,"has_conflicts":false,"blocking_discussions_resolved":true,"detailed_merge_status":"mergeable","target_branch":"release/1.x","reviewers":[]}}"#
                ),
            ),
        ),
        (
            Method::Get,
            approvals,
            json(200, r#"{"approved":true,"approved_by":[]}"#),
        ),
        (
            Method::Get,
            PROJECT,
            json(
                200,
                r#"{"id":3,"merge_trains_enabled":true,"merge_pipelines_enabled":true}"#,
            ),
        ),
    ];
    script.extend(rest);
    script
}

#[test]
fn gitlab_reads_a_merge_train_as_a_merge_queue() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let car = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/merge_requests/4";
    let train = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/release%2F1.x?scope=active&sort=asc&per_page=100";
    // Not on the train: GitLab answers 404, and it can be added.
    let client = Recorded::new(gitlab_train_script(
        mr,
        "opened",
        vec![(
            Method::Get,
            car,
            json(404, r#"{"message":"404 Not Found"}"#),
        )],
    ));
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            train: true,
            ..MergeQueue::default()
        })
    );
    assert_eq!(readiness.state, Some(ItemState::Open));
    assert!(client.finished());
    // On it, second of the cars on its branch's train, oldest first.
    let client = Recorded::new(gitlab_train_script(
        mr,
        "opened",
        vec![
            (
                Method::Get,
                car,
                json(
                    200,
                    r#"{"id":267,"merge_request":{"id":273,"iid":4,"project_id":3,"title":"Speed up","state":"opened"},"user":{"id":1,"username":"root"},"pipeline":{"id":237,"status":"running"},"created_at":"2022-10-31T19:06:05.725Z","updated_at":"2022-10-31T19:06:05.725Z","target_branch":"release/1.x","status":"fresh","merged_at":null,"duration":null}"#,
                ),
            ),
            (
                Method::Get,
                train,
                json(
                    200,
                    r#"[{"id":260,"merge_request":{"iid":2},"target_branch":"release/1.x","status":"idle"},{"id":267,"merge_request":{"iid":4},"target_branch":"release/1.x","status":"fresh"},{"id":270,"merge_request":{"iid":9},"target_branch":"release/1.x","status":"fresh"}]"#,
                ),
            ),
        ],
    ));
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: Some(2),
            train: true,
            ..MergeQueue::default()
        })
    );
    assert!(client.finished());
    // The train merged it: its car is kept, as merged, and the merge
    // request says so.
    let client = Recorded::new(gitlab_train_script(
        mr,
        "merged",
        vec![(
            Method::Get,
            car,
            json(
                200,
                r#"{"id":267,"target_branch":"release/1.x","status":"merged","merged_at":"2022-10-31T19:16:05.725Z","duration":70}"#,
            ),
        )],
    ));
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            train: true,
            ..MergeQueue::default()
        })
    );
    assert_eq!(readiness.state, Some(ItemState::Merged));
    assert!(client.finished());
}

#[test]
fn gitlab_adds_a_merge_request_to_its_train_and_takes_it_off() {
    let car = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/merge_requests/4";
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let status = |status: &str| {
        json(
            200,
            &format!(r#"{{"iid":4,"state":"opened","detailed_merge_status":"{status}"}}"#),
        )
    };
    let no_way_on = || {
        json(
            400,
            r#"{"message":"400 Bad request - No available merge train strategy"}"#,
        )
    };
    let client = Recorded::new(vec![
        (Method::Post, car, json(201, "[]")),
        // Its pipeline is still running: refused now, so asked to board
        // once it has passed, which GitLab accepts for later.
        (Method::Post, car, no_way_on()),
        (Method::Get, mr, status("ci_still_running")),
        (Method::Post, car, json(202, "[]")),
        // Before GitLab 17.5 the refusal said it failed to merge.
        (
            Method::Post,
            car,
            json(400, r#"{"message":"400 Bad request - Failed to merge"}"#),
        ),
        (Method::Get, mr, status("ci_must_pass")),
        (Method::Post, car, json(202, "[]")),
        // The same refusal for one still to be approved: not asked to
        // board later, which would skip saying why.
        (Method::Post, car, no_way_on()),
        (Method::Get, mr, status("not_approved")),
        // Another refusal, or the host's trouble, is said as it is.
        (
            Method::Post,
            car,
            json(400, r#"{"message":"The merge request is a draft"}"#),
        ),
        (Method::Post, car, json(502, r#"{"message":"Bad Gateway"}"#)),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/cancel_merge_when_pipeline_succeeds",
            json(201, "{}"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    block_on(gitlab.enqueue_pull_request("t", "team/engine", 4, Some("abc1"))).unwrap();
    block_on(gitlab.enqueue_pull_request("t", "team/engine", 4, Some("abc1"))).unwrap();
    block_on(gitlab.enqueue_pull_request("t", "team/engine", 4, None)).unwrap();
    let unapproved =
        block_on(gitlab.enqueue_pull_request("t", "team/engine", 4, None)).unwrap_err();
    assert_eq!(
        unapproved.to_string(),
        "400 Bad request - No available merge train strategy"
    );
    let refused = block_on(gitlab.enqueue_pull_request("t", "team/engine", 4, None)).unwrap_err();
    assert_eq!(refused.to_string(), "The merge request is a draft");
    let down = block_on(gitlab.enqueue_pull_request("t", "team/engine", 4, None)).unwrap_err();
    assert!(
        matches!(down, bonsai_providers::Error::Status { status: 502, .. }),
        "{down:?}"
    );
    block_on(gitlab.dequeue_pull_request("t", "team/engine", 4)).unwrap();
    assert!(client.finished());
    let bodies: Vec<serde_json::Value> = client
        .requests()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap_or_default())
        .collect();
    assert_eq!(bodies[0], serde_json::json!({"sha": "abc1"}));
    assert_eq!(bodies[1], serde_json::json!({"sha": "abc1"}));
    assert_eq!(
        bodies[3],
        serde_json::json!({"sha": "abc1", "auto_merge": true, "when_pipeline_succeeds": true})
    );
    assert_eq!(
        bodies[6],
        serde_json::json!({"auto_merge": true, "when_pipeline_succeeds": true})
    );
}

#[test]
fn gitlab_reads_a_merge_request_set_to_board_and_one_being_merged() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let car = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/merge_requests/4";
    let train = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/release%2F1.x?scope=active&sort=asc&per_page=100";
    // Set to board once its pipeline passes: not on the train yet, so
    // GitLab answers 404 for its car. Before, it read as off the train.
    let mut script = gitlab_train_script(
        mr,
        "opened",
        vec![(
            Method::Get,
            car,
            json(404, r#"{"message":"404 Not Found"}"#),
        )],
    );
    script[0].2 = json(
        200,
        r#"{"iid":4,"state":"opened","detailed_merge_status":"ci_still_running","target_branch":"release/1.x","merge_when_pipeline_succeeds":true,"auto_merge_strategy":"add_to_merge_train_when_checks_pass","reviewers":[]}"#,
    );
    let client = Recorded::new(script);
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: None,
            entry: Some(QueueEntryState::Scheduled),
            train: true,
            ..MergeQueue::default()
        })
    );
    assert!(client.finished());
    // Being merged: still on the train, and no longer to be taken off.
    // Before, it read as off the train.
    let client = Recorded::new(gitlab_train_script(
        mr,
        "opened",
        vec![
            (
                Method::Get,
                car,
                json(
                    200,
                    r#"{"id":267,"target_branch":"release/1.x","status":"merging"}"#,
                ),
            ),
            (
                Method::Get,
                train,
                json(
                    200,
                    r#"[{"id":267,"merge_request":{"iid":4},"target_branch":"release/1.x","status":"merging"}]"#,
                ),
            ),
        ],
    ));
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            queued: true,
            position: Some(1),
            entry: Some(QueueEntryState::Locked),
            train: true,
            ..MergeQueue::default()
        })
    );
    assert!(client.finished());
}

#[test]
fn gitlab_fails_a_read_of_the_train_it_couldnt_make() {
    let mr = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
    let car = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/merge_requests/4";
    let train = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_trains/release%2F1.x?scope=active&sort=asc&per_page=100";
    let on = json(
        200,
        r#"{"id":267,"target_branch":"release/1.x","status":"fresh"}"#,
    );
    // The project's settings, its car, or its place couldn't be read for
    // the host's trouble or a rate limit. Before, each read as no trains
    // or off the train; now the read fails, to be made again, and what
    // was read before stays.
    let mut project_down = gitlab_train_script(mr, "opened", Vec::new());
    project_down[2].2 = json(503, r#"{"message":"Service Unavailable"}"#);
    let car_down = gitlab_train_script(
        mr,
        "opened",
        vec![(Method::Get, car, json(500, r#"{"message":"500"}"#))],
    );
    let car_limited = gitlab_train_script(
        mr,
        "opened",
        vec![(Method::Get, car, json(429, r#"{"message":"Retry later"}"#))],
    );
    let place_down = gitlab_train_script(
        mr,
        "opened",
        vec![
            (Method::Get, car, on.clone()),
            (
                Method::Get,
                train,
                json(502, r#"{"message":"Bad Gateway"}"#),
            ),
        ],
    );
    for (script, what) in [
        (project_down, "the project"),
        (car_down, "the car"),
        (car_limited, "the car, limited"),
        (place_down, "the place"),
    ] {
        let client = Recorded::new(script);
        let error =
            block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4)).expect_err(what);
        assert!(
            matches!(
                error,
                bonsai_providers::Error::Status { .. } | bonsai_providers::Error::RateLimited(..)
            ),
            "{what}: {error:?}"
        );
    }
    // A project the viewer may not see the settings of has no trains,
    // and one whose car is out of sight is off the train, as ever.
    let mut project_hidden = gitlab_train_script(mr, "opened", Vec::new());
    project_hidden[2].2 = json(403, r#"{"message":"403 Forbidden"}"#);
    let client = Recorded::new(project_hidden);
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(readiness.merge_queue, None);
    assert!(client.finished());
    let client = Recorded::new(gitlab_train_script(
        mr,
        "opened",
        vec![(
            Method::Get,
            car,
            json(403, r#"{"message":"403 Forbidden"}"#),
        )],
    ));
    let readiness = block_on(GitLab::new(&client).merge_readiness("t", "team/engine", 4))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.merge_queue,
        Some(MergeQueue {
            train: true,
            ..MergeQueue::default()
        })
    );
    assert!(client.finished());
}

#[test]
fn azure_devops_reads_where_a_forks_branch_is() {
    let pull = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22?api-version=7.1";
    let evaluations = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/policy/evaluations?artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fa7573007%2F22&api-version=7.1-preview.1";
    let body = r#"{"repository":{"id":"3411ebc1","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"}},"pullRequestId":22,"status":"active","isDraft":false,"mergeStatus":"succeeded","sourceRefName":"refs/heads/fast","targetRefName":"refs/heads/main","forkSource":{"name":"refs/heads/fast","repository":{"id":"f0f0a1b2-0000-4000-8000-000000000001","name":"app.grace","project":{"id":"b1b1","name":"Sandbox"}}},"reviewers":[]}"#;
    // The fork is asked for by its id, at the organization: it may be in
    // another project.
    let fork = "https://dev.azure.com/fabrikam/_apis/git/repositories/f0f0a1b2-0000-4000-8000-000000000001?api-version=7.1";
    let client = Recorded::new(vec![
        (Method::Get, pull, json(200, body)),
        (
            Method::Get,
            evaluations,
            json(200, r#"{"count":0,"value":[]}"#),
        ),
        (
            Method::Get,
            fork,
            json(
                200,
                r#"{"id":"f0f0a1b2-0000-4000-8000-000000000001","name":"app.grace","project":{"id":"b1b1","name":"Sandbox"},"remoteUrl":"https://fabrikam@dev.azure.com/fabrikam/Sandbox/_git/app.grace","sshUrl":"git@ssh.dev.azure.com:v3/fabrikam/Sandbox/app.grace","webUrl":"https://dev.azure.com/fabrikam/Sandbox/_git/app.grace","isFork":true}"#,
            ),
        ),
        // A fork that can't be read, such as one in a project the
        // viewer can't see, is left unknown; the rest is still said.
        (Method::Get, pull, json(200, body)),
        (
            Method::Get,
            evaluations,
            json(200, r#"{"count":0,"value":[]}"#),
        ),
        (
            Method::Get,
            fork,
            json(
                404,
                r#"{"message":"TF401019: The Git repository does not exist."}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    let readiness = block_on(azure.merge_readiness("t", "fabrikam/Fiber Cloud/app", 22))
        .unwrap()
        .unwrap();
    assert_eq!(
        readiness.fork,
        Some(ForkHead {
            owner: "app.grace".into(),
            https_url: "https://fabrikam@dev.azure.com/fabrikam/Sandbox/_git/app.grace".into(),
            ssh_url: Some("git@ssh.dev.azure.com:v3/fabrikam/Sandbox/app.grace".into()),
            maintainers_can_push: None,
        })
    );
    assert_eq!(readiness.blockers, Vec::new());
    let readiness = block_on(azure.merge_readiness("t", "fabrikam/Fiber Cloud/app", 22))
        .unwrap()
        .unwrap();
    assert_eq!(readiness.fork, None);
    assert!(client.finished());
}

#[test]
fn azure_devops_says_when_it_couldnt_reach_the_fork() {
    let pull = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22?api-version=7.1";
    let evaluations = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/policy/evaluations?artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fa7573007%2F22&api-version=7.1-preview.1";
    let body = r#"{"repository":{"id":"3411ebc1","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"}},"pullRequestId":22,"status":"active","isDraft":false,"mergeStatus":"succeeded","sourceRefName":"refs/heads/fast","targetRefName":"refs/heads/main","forkSource":{"name":"refs/heads/fast","repository":{"id":"f0f0a1b2-0000-4000-8000-000000000001","name":"app.grace","project":{"id":"b1b1","name":"Sandbox"}}},"reviewers":[]}"#;
    let fork = "https://dev.azure.com/fabrikam/_apis/git/repositories/f0f0a1b2-0000-4000-8000-000000000001?api-version=7.1";
    let mut script = Vec::new();
    // The host's trouble, and one that it limits requests: before, each
    // read as a fork that can't be read, and Check Out took the branch
    // from the wrong repository. Now the read fails, to be made again.
    for status in [503, 429] {
        script.push((Method::Get, pull, json(200, body)));
        script.push((
            Method::Get,
            evaluations,
            json(200, r#"{"count":0,"value":[]}"#),
        ));
        script.push((Method::Get, fork, json(status, r#"{"message":"Busy"}"#)));
    }
    // One the viewer may not see is unknown, as ever.
    script.push((Method::Get, pull, json(200, body)));
    script.push((
        Method::Get,
        evaluations,
        json(200, r#"{"count":0,"value":[]}"#),
    ));
    script.push((Method::Get, fork, json(403, r#"{"message":"TF401027"}"#)));
    let client = Recorded::new(script);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    let busy = block_on(azure.merge_readiness("t", "fabrikam/Fiber Cloud/app", 22)).unwrap_err();
    assert!(
        matches!(busy, bonsai_providers::Error::Status { status: 503, .. }),
        "{busy:?}"
    );
    let limited = block_on(azure.merge_readiness("t", "fabrikam/Fiber Cloud/app", 22)).unwrap_err();
    assert!(
        matches!(limited, bonsai_providers::Error::RateLimited(..)),
        "{limited:?}"
    );
    let hidden = block_on(azure.merge_readiness("t", "fabrikam/Fiber Cloud/app", 22))
        .unwrap()
        .unwrap();
    assert_eq!(hidden.fork, None);
    assert!(client.finished());
}

#[test]
fn bitbucket_says_where_a_fork_is_from_its_name() {
    // Nothing to ask: a fork is at its workspace and name.
    let bitbucket = Bitbucket::new(Offline);
    assert_eq!(
        bitbucket.fork_named("grace/engine"),
        Some(ForkHead {
            owner: "grace".into(),
            https_url: "https://bitbucket.org/grace/engine.git".into(),
            ssh_url: Some("git@bitbucket.org:grace/engine.git".into()),
            maintainers_can_push: None,
        })
    );
    // Nothing that isn't a workspace and a repository's name becomes a
    // URL handed to Git.
    for odd in [
        "",
        "grace",
        "grace/",
        "/engine",
        "a/b/c",
        "grace/en gine",
        "gr@ce/engine",
        "-x/engine",
        "grace/..",
        "grace/engine.git:x",
    ] {
        assert_eq!(bitbucket.fork_named(odd), None, "{odd:?}");
    }
    // A host that says where forks are when asked has nothing to say
    // from a name.
    assert_eq!(GitHub::new(Offline).fork_named("grace/engine"), None);
}
