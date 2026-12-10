//! Reads that fill in part of an answer: who approved, a fork's address,
//! a branch's rules, a commit's statuses. A host that won't say (404,
//! 403) leaves that part out. One that couldn't be reached, is limiting
//! requests or had trouble of its own hasn't said anything: the whole
//! read fails, so the app keeps what it showed and asks again, rather
//! than showing an approval, a fork or a failed check as not there.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, Error, GitHub, GitLab, Gitea, MergeBlocker, Method, Provider, Response,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

/// Answers a host gives when it won't say: the part is left out.
fn wont_say() -> Vec<Response> {
    vec![
        json(404, r#"{"message":"404 Not Found"}"#),
        json(403, r#"{"message":"403 Forbidden"}"#),
        // Something that isn't what was asked for.
        json(200, "<html>Sign in</html>"),
    ]
}

/// Answers that say nothing about what was asked, with the error each
/// one is on `host`: the read fails with it.
fn no_answer(host: &str) -> Vec<(Response, Error)> {
    vec![
        (
            json(502, ""),
            Error::Status {
                host: host.to_owned(),
                status: 502,
            },
        ),
        (
            with_header(json(429, ""), "Retry-After", "60"),
            Error::RateLimited(String::new(), None),
        ),
    ]
}

/// Runs `read` against `script` with each answer at `at`: it fails when
/// the host didn't answer, and works when it won't say.
fn each_answer<T: std::fmt::Debug>(
    host: &str,
    script: &[(Method, String, Response)],
    at: usize,
    read: impl Fn(&Recorded) -> Result<T, Error>,
    without: impl Fn(T),
) {
    let with = |answer: Response| {
        let mut script: Vec<(Method, &str, Response)> = script
            .iter()
            .map(|(method, url, response)| (*method, url.as_str(), response.clone()))
            .collect();
        script[at].2 = answer;
        Recorded::new(script)
    };
    for (answer, error) in no_answer(host) {
        let client = with(answer);
        let failed = read(&client).expect_err("a host that didn't answer fails the read");
        // A rate limit names the host and says when to ask again,
        // which aren't compared.
        match (&failed, &error) {
            (Error::RateLimited(..), Error::RateLimited(..)) => {}
            _ => assert_eq!(failed, error),
        }
        assert!(failed.is_no_answer());
        assert!(client.finished(), "{failed:?}");
    }
    for answer in wont_say() {
        let status = answer.status;
        let client = with(answer);
        let read = read(&client).unwrap_or_else(|error| panic!("{status}: {error:?}"));
        without(read);
        assert!(client.finished(), "{status}");
    }
}

fn get(url: impl Into<String>, body: &str) -> (Method, String, Response) {
    (Method::Get, url.into(), json(200, body))
}

const MR: &str = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";
const PROJECT: &str = "https://gitlab.com/api/v4/projects/team%2Fengine";
const NO_TRAINS: &str =
    r#"{"id":3,"path_with_namespace":"team/engine","merge_trains_enabled":false}"#;
const APPROVALS: &str = r#"{"approvals_required":2,"approvals_left":1,"approved_by":[{"user":{"id":1,"username":"root","name":"Administrator"}}]}"#;

fn gitlab_readiness(client: &Recorded) -> Result<bonsai_providers::MergeReadiness, Error> {
    block_on(GitLab::new(client).merge_readiness("t", "team/engine", 4)).map(Option::unwrap)
}

#[test]
fn gitlab_approvals_that_werent_answered_fail_the_merge_read() {
    let script = [
        get(
            MR,
            r#"{"iid":4,"state":"opened","draft":false,"has_conflicts":false,"detailed_merge_status":"not_approved","reviewers":[{"id":2,"username":"ryley","name":"Nico"}]}"#,
        ),
        get(format!("{MR}/approvals"), APPROVALS),
        get(PROJECT, NO_TRAINS),
    ];
    each_answer("gitlab.com", &script, 1, gitlab_readiness, |readiness| {
        // Still not approved, by how many nobody said.
        assert_eq!(
            readiness.blockers,
            [MergeBlocker::Approvals {
                approved: 0,
                required: None,
                requested: vec!["ryley".into()],
            }]
        );
    });
}

#[test]
fn gitlab_reviewers_that_werent_answered_fail_the_merge_read() {
    let script = [
        get(
            MR,
            r#"{"iid":4,"draft":false,"has_conflicts":false,"detailed_merge_status":"requested_changes","reviewers":[]}"#,
        ),
        get(format!("{MR}/approvals"), APPROVALS),
        get(PROJECT, NO_TRAINS),
        get(
            format!("{MR}/reviewers"),
            r#"[{"user":{"id":1,"name":"John","username":"user1"},"state":"requested_changes"}]"#,
        ),
    ];
    each_answer("gitlab.com", &script, 3, gitlab_readiness, |readiness| {
        // Changes were asked for, by whom nobody said.
        assert!(
            readiness
                .blockers
                .contains(&MergeBlocker::ChangesRequested(Vec::new())),
            "{:?}",
            readiness.blockers
        );
    });
}

#[test]
fn a_gitlab_fork_that_wasnt_answered_fails_the_merge_read() {
    let script = [
        get(
            MR,
            r#"{"iid":4,"state":"opened","draft":false,"has_conflicts":false,"detailed_merge_status":"mergeable","source_project_id":9,"target_project_id":3,"source_branch":"fast","allow_collaboration":true,"reviewers":[]}"#,
        ),
        get(format!("{MR}/approvals"), APPROVALS),
        get(PROJECT, NO_TRAINS),
        get(
            "https://gitlab.com/api/v4/projects/9",
            r#"{"id":9,"path":"engine","web_url":"https://gitlab.com/grace/engine","path_with_namespace":"grace/engine","ssh_url_to_repo":"git@gitlab.com:grace/engine.git","http_url_to_repo":"https://gitlab.com/grace/engine.git","namespace":{"id":5,"full_path":"grace"}}"#,
        ),
    ];
    // Before, the branch read as one of the repository itself: checking
    // it out would have looked for it on the wrong remote.
    each_answer("gitlab.com", &script, 3, gitlab_readiness, |readiness| {
        assert_eq!(readiness.fork, None);
    });
    // And read, it says where the fork is.
    let script: Vec<(Method, &str, Response)> = script
        .iter()
        .map(|(m, u, r)| (*m, u.as_str(), r.clone()))
        .collect();
    let fork = gitlab_readiness(&Recorded::new(script)).unwrap().fork;
    assert_eq!(fork.unwrap().owner, "grace");
}

#[test]
fn gitlab_approvals_that_werent_answered_fail_the_reviewers_read() {
    let script = [
        get(
            format!("{MR}/reviewers"),
            r#"[{"user":{"id":11,"username":"linus","name":"Linus"},"state":"unreviewed"}]"#,
        ),
        get(
            format!("{MR}/approvals"),
            r#"{"approved_by":[{"user":{"id":15,"username":"ada","name":"Ada"}}]}"#,
        ),
    ];
    each_answer(
        "gitlab.com",
        &script,
        1,
        |client| {
            block_on(GitLab::new(client).reviewer_states("t", "team/engine", 4)).map(Option::unwrap)
        },
        // The reviewers alone: who approved without being asked isn't
        // told.
        |states| assert_eq!(states.len(), 1),
    );
}

const GITHUB_PULL: &str = r#"{"data":{"repository":{"pullRequest":{
  "isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":"REVIEW_REQUIRED",
  "isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"baseRefName":"main",
  "baseRef":{"refUpdateRule":{"requiredApprovingReviewCount":1,"requiredStatusCheckContexts":[],"requiresConversationResolution":false}},
  "reviewRequests":{"nodes":[]},"latestOpinionatedReviews":{"nodes":[]},"reviewThreads":{"nodes":[]},
  "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}
}}}}"#;

#[test]
fn github_rulesets_that_werent_answered_fail_the_merge_read() {
    let script = [
        (
            Method::Post,
            "https://api.github.com/graphql".to_owned(),
            json(200, GITHUB_PULL),
        ),
        get(
            "https://api.github.com/repos/ada/engine/rules/branches/main?per_page=100",
            r#"[{"type":"pull_request","ruleset_source_type":"Repository","ruleset_source":"ada/engine","ruleset_id":42,"parameters":{"required_approving_review_count":2,"dismiss_stale_reviews_on_push":false,"require_code_owner_review":false,"require_last_push_approval":false,"required_review_thread_resolution":false}}]"#,
        ),
    ];
    each_answer(
        "github.com",
        &script,
        1,
        |client| {
            block_on(GitHub::new(client).merge_readiness("t", "ada/engine", 7)).map(Option::unwrap)
        },
        // The classic rule's one approval, not the ruleset's two.
        |readiness| {
            assert_eq!(
                readiness.blockers,
                [MergeBlocker::Approvals {
                    approved: 0,
                    required: Some(1),
                    requested: Vec::new(),
                }]
            );
        },
    );
}

#[test]
fn github_statuses_that_werent_answered_fail_the_checks_read() {
    let script = [
        get(
            "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100",
            r#"{"total_count":1,"check_runs":[{"name":"core","status":"completed","conclusion":"success","html_url":null}]}"#,
        ),
        get(
            "https://api.github.com/repos/ada/engine/commits/abc123/status?per_page=100",
            r#"{"state":"failure","statuses":[{"context":"ci/jenkins","state":"error","target_url":""}]}"#,
        ),
    ];
    // Before, a status that failed went unshown: the commit read as all
    // green.
    each_answer(
        "github.com",
        &script,
        1,
        |client| block_on(GitHub::new(client).checks("t", "ada/engine", "abc123")),
        |checks| assert_eq!(checks.len(), 1),
    );
}

#[test]
fn github_threads_that_werent_answered_fail_the_line_comments_read() {
    let script = [
        get(
            "https://api.github.com/repos/ada/engine/pulls/7/comments?per_page=100",
            r#"[{"id":104,"path":"src/a.rs","line":12,"side":"RIGHT","user":{"login":"grace"},"body":"Rename?","created_at":"2026-11-12T09:00:00Z"}]"#,
        ),
        (
            Method::Post,
            "https://api.github.com/graphql".to_owned(),
            json(
                200,
                r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[{"id":"T_1","isResolved":true,"comments":{"nodes":[{"databaseId":104}]}}]}}}}}"#,
            ),
        ),
    ];
    // Before, a resolved thread came back as an open one.
    each_answer(
        "github.com",
        &script,
        1,
        |client| block_on(GitHub::new(client).line_comments("t", "ada/engine", 7)),
        |comments| assert_eq!(comments.len(), 1),
    );
}

const GITEA: &str = "https://codeberg.org/api/v1/repos/ada/engine";
const GITEA_PULL: &str = r#"{"number":7,"draft":false,"mergeable":true,"head":{"ref":"fast","sha":"abc123"},"base":{"ref":"main"},"requested_reviewers":[]}"#;

fn gitea_readiness(client: &Recorded) -> Result<bonsai_providers::MergeReadiness, Error> {
    block_on(Gitea::new(client, "codeberg.org").merge_readiness("t", "ada/engine", 7))
        .map(Option::unwrap)
}

#[test]
fn a_gitea_branch_that_wasnt_answered_fails_the_merge_read() {
    let script = [
        get(format!("{GITEA}/pulls/7"), GITEA_PULL),
        get(
            format!("{GITEA}/branches/main"),
            r#"{"name":"main","protected":false}"#,
        ),
    ];
    each_answer("codeberg.org", &script, 1, gitea_readiness, |readiness| {
        assert_eq!(readiness.blockers, Vec::new());
    });
}

#[test]
fn gitea_reviews_that_werent_answered_fail_the_merge_read() {
    let script = [
        get(format!("{GITEA}/pulls/7"), GITEA_PULL),
        get(
            format!("{GITEA}/branches/main"),
            r#"{"name":"main","protected":true,"required_approvals":1,"enable_status_check":false,"status_check_contexts":[],"effective_branch_protection_name":""}"#,
        ),
        get(
            format!("{GITEA}/pulls/7/reviews?limit=50"),
            r#"[{"id":3,"user":{"id":4,"login":"ken"},"state":"APPROVED","official":true,"dismissed":false}]"#,
        ),
    ];
    // Before, an approved pull request read as waiting for approval.
    each_answer("codeberg.org", &script, 2, gitea_readiness, |readiness| {
        assert_eq!(
            readiness.blockers,
            [MergeBlocker::Approvals {
                approved: 0,
                required: Some(1),
                requested: Vec::new(),
            }]
        );
    });
}

#[test]
fn gitea_statuses_that_werent_answered_fail_the_merge_read() {
    let script = [
        get(format!("{GITEA}/pulls/7"), GITEA_PULL),
        get(
            format!("{GITEA}/branches/main"),
            r#"{"name":"main","protected":true,"required_approvals":0,"enable_status_check":true,"status_check_contexts":["lint"],"effective_branch_protection_name":""}"#,
        ),
        get(format!("{GITEA}/pulls/7/reviews?limit=50"), "[]"),
        get(
            format!("{GITEA}/commits/abc123/status"),
            r#"{"state":"success","statuses":[{"id":2,"status":"success","context":"lint"}]}"#,
        ),
    ];
    each_answer("codeberg.org", &script, 3, gitea_readiness, |readiness| {
        assert_eq!(
            readiness.blockers,
            [MergeBlocker::ChecksPending(vec!["lint".into()])]
        );
    });
}

#[test]
fn a_gitea_rule_that_wasnt_answered_fails_the_merge_read() {
    let script = [
        get(format!("{GITEA}/pulls/7"), GITEA_PULL),
        get(
            format!("{GITEA}/branches/main"),
            r#"{"name":"main","protected":true,"required_approvals":0,"enable_status_check":false,"status_check_contexts":[],"effective_branch_protection_name":"main"}"#,
        ),
        get(
            format!("{GITEA}/pulls/7/reviews?limit=50"),
            r#"[{"id":2,"user":{"id":2,"login":"linus"},"state":"REQUEST_CHANGES","official":true,"dismissed":false}]"#,
        ),
        get(
            format!("{GITEA}/branch_protections/main"),
            r#"{"rule_name":"main","block_on_rejected_reviews":true}"#,
        ),
    ];
    // Before, a request for changes that holds the merge read as none.
    each_answer("codeberg.org", &script, 3, gitea_readiness, |readiness| {
        assert_eq!(readiness.blockers, Vec::new());
    });
}

#[test]
fn a_bitbucket_diff_that_wasnt_answered_fails_the_files_read() {
    let repo = "https://api.bitbucket.org/2.0/repositories/analytical/engine";
    let script = [
        get(
            format!("{repo}/pullrequests/12/diffstat?pagelen=100"),
            r#"{"values":[{"status":"modified","lines_added":1,"lines_removed":0,"old":{"path":"a.md"},"new":{"path":"a.md"}}]}"#,
        ),
        get(
            format!("{repo}/pullrequests/12/diff"),
            "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1 +1,2 @@\n x\n+y\n",
        ),
    ];
    let files = |client: &Recorded| {
        block_on(Bitbucket::new(client).changed_files("t", "analytical/engine", 12))
    };
    // Before, every file showed with no lines to read.
    let no_lines = |files: Vec<bonsai_providers::ChangedFile>| {
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.md");
    };
    let mut wont = wont_say();
    // A diff with nothing in it is read as one, not refused.
    wont.pop();
    each_answer("bitbucket.org", &script, 1, files, no_lines);
    // A diff too large to make is Bitbucket's 555: the files still list.
    let mut script: Vec<(Method, &str, Response)> = script
        .iter()
        .map(|(m, u, r)| (*m, u.as_str(), r.clone()))
        .collect();
    script[1].2 = json(555, "");
    let client = Recorded::new(script);
    no_lines(files(&client).unwrap());
}

#[test]
fn azure_policies_that_werent_answered_fail_the_merge_read() {
    let script = [
        get(
            "https://dev.azure.com/fabrikam/Fiber/_apis/git/repositories/app/pullRequests/22?api-version=7.1",
            r#"{"repository":{"id":"3411ebc1","name":"app","project":{"id":"a7573007","name":"Fiber"}},"pullRequestId":22,"status":"active","isDraft":false,"mergeStatus":"succeeded","sourceRefName":"refs/heads/fast","targetRefName":"refs/heads/main","reviewers":[]}"#,
        ),
        get(
            "https://dev.azure.com/fabrikam/Fiber/_apis/policy/evaluations?artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fa7573007%2F22&api-version=7.1-preview.1",
            r#"{"count":1,"value":[{"evaluationId":"3","status":"queued","configuration":{"id":20,"isEnabled":true,"isBlocking":true,"settings":{},"type":{"id":"40e92b44-2fe1-4dd6-b3d8-74a9c21d0c6e","displayName":"Work item linking"}}}]}"#,
        ),
    ];
    // Before, a pull request a policy holds back read as ready to merge.
    each_answer(
        "dev.azure.com",
        &script,
        1,
        |client| {
            block_on(
                AzureDevOps::new(client, "dev.azure.com/fabrikam").merge_readiness(
                    "t",
                    "fabrikam/Fiber/app",
                    22,
                ),
            )
            .map(Option::unwrap)
        },
        |readiness| {
            assert_eq!(readiness.blockers, Vec::new());
        },
    );
}
