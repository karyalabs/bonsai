//! Why a pull request can't be merged yet, against responses shaped like
//! each host's documented ones.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, GitHub, GitLab, Gitea, MergeBlocker, MergeQueue, MergeReadiness,
    Method, Provider,
};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json};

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
        }
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["variables"]["number"], 7);
    assert!(client.finished());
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
        Some(MergeQueue { position: Some(3) })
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
    block_on(GitHub::new(&client).enqueue_pull_request("t", "ada/engine", 7)).unwrap();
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
    assert_eq!(readiness.blockers, vec![MergeBlocker::Conflicts]);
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
                r#"{"repository":{"id":"3411ebc1","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"}},"pullRequestId":22,"status":"active","isDraft":false,"mergeStatus":"conflicts","sourceRefName":"refs/heads/fast","targetRefName":"refs/heads/main","reviewers":[{"vote":10,"displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},{"vote":0,"displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"},{"vote":0,"displayName":"[Fiber Cloud]\\Reviewers","isContainer":true}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/policy/evaluations?artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fa7573007%2F22&api-version=7.1-preview.1",
            json(
                200,
                r#"{"count":4,"value":[
                  {"evaluationId":"1","status":"rejected","configuration":{"id":18,"isEnabled":true,"isBlocking":true,"settings":{"minimumApproverCount":2,"creatorVoteCounts":false},"type":{"id":"fa4e907d-c16b-4a4c-9dfa-4906e5d171dd","displayName":"Minimum number of reviewers"}}},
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
            MergeBlocker::Approvals {
                approved: 1,
                required: Some(2),
                requested: vec!["Johnnie McLeod".into()],
            },
            MergeBlocker::Other("The Work item linking policy isn't met yet.".into()),
            MergeBlocker::ChecksFailing(vec!["CI build".into()]),
        ]
    );
    assert!(client.finished());
}

#[test]
fn hosts_bonsai_doesnt_ask_report_nothing() {
    let bitbucket = Bitbucket::new(Offline);
    assert_eq!(
        block_on(bitbucket.merge_readiness("t", "ada/engine", 7)).unwrap(),
        None
    );
    let error = block_on(bitbucket.enqueue_pull_request("t", "ada/engine", 7)).unwrap_err();
    assert!(error.to_string().contains("merge queue"), "{error}");
}
