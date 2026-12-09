//! The pull requests that hold a commit, against responses shaped like the
//! documented ones.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, Error, GitHub, GitLab, Gitea, ItemState, Method, Provider, PullRequest,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

fn rows(list: &[PullRequest]) -> Vec<(u64, &str, ItemState, &str)> {
    list.iter()
        .map(|p| (p.number, p.title.as_str(), p.state, p.head.as_str()))
        .collect()
}

fn github_pull(number: u64, title: &str, merged: bool, base_repo: &str) -> String {
    let merged_at = if merged {
        r#""2026-11-12T09:00:00Z""#
    } else {
        "null"
    };
    let state = if merged { "closed" } else { "open" };
    format!(
        r#"{{"number":{number},"title":"{title}","body":"Why","user":{{"login":"ada"}},"state":"{state}","draft":false,"merged_at":{merged_at},
  "head":{{"ref":"sync-{number}","sha":"aaa{number}","repo":{{"full_name":"ada/engine"}}}},
  "base":{{"ref":"main","sha":"bbb","repo":{{"full_name":"{base_repo}"}}}},
  "labels":[],"requested_reviewers":[],"assignees":[],"milestone":null,
  "created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z",
  "html_url":"https://github.com/{base_repo}/pull/{number}","merge_commit_sha":"{SHA}"}}"#
    )
}

#[test]
fn github_lists_the_pull_requests_that_hold_a_commit() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!("https://api.github.com/repos/ada/engine/commits/{SHA}/pulls?per_page=100"),
        json(
            200,
            &format!(
                "[{},{},{}]",
                github_pull(42, "Faster sync", true, "ada/engine"),
                github_pull(45, "Follow-up", false, "ada/engine"),
                // A fork's pull request that holds the commit too.
                github_pull(7, "In a fork", false, "grace/engine"),
            ),
        ),
    )]);
    let github = GitHub::new(&client);
    assert!(github.can_find_commit_pulls());
    let list = block_on(github.commit_pull_requests("t", "ada/engine", SHA)).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (42, "Faster sync", ItemState::Merged, "sync-42"),
            (45, "Follow-up", ItemState::Open, "sync-45"),
        ]
    );
    assert_eq!(list[0].web_url, "https://github.com/ada/engine/pull/42");
}

#[test]
fn github_finds_none_for_a_commit_it_hasnt_seen() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!("https://api.github.com/repos/ada/engine/commits/{SHA}/pulls?per_page=100"),
        json(
            422,
            r#"{"message":"No commit found for SHA: 6dcb09b","documentation_url":"https://docs.github.com/rest"}"#,
        ),
    )]);
    let list = block_on(GitHub::new(&client).commit_pull_requests("t", "ada/engine", SHA)).unwrap();
    assert_eq!(list, Vec::new());
}

#[test]
fn github_still_reports_an_expired_sign_in() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!("https://api.github.com/repos/ada/engine/commits/{SHA}/pulls?per_page=100"),
        json(401, r#"{"message":"Bad credentials"}"#),
    )]);
    let error =
        block_on(GitHub::new(&client).commit_pull_requests("t", "ada/engine", SHA)).unwrap_err();
    assert!(matches!(error, Error::Unauthorized(_)));
}

#[test]
fn gitlab_lists_the_merge_requests_associated_with_a_commit() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!(
            "https://gitlab.com/api/v4/projects/ada%2Fengine/repository/commits/{SHA}/merge_requests?per_page=100"
        ),
        json(
            200,
            r#"[{"id":45,"iid":1,"project_id":35,"title":"Add new file","description":"","state":"merged",
  "created_at":"2026-03-26T17:26:30.916Z","updated_at":"2026-03-26T17:26:30.916Z",
  "target_branch":"main","source_branch":"test-branch","upvotes":0,"downvotes":0,
  "author":{"web_url":"https://gitlab.com/janedoe","name":"Jane Doe","username":"janedoe","state":"active","id":28},
  "assignee":null,"source_project_id":35,"target_project_id":35,"labels":[],"draft":false,"work_in_progress":false,
  "milestone":null,"merge_when_pipeline_succeeds":false,"merge_status":"can_be_merged",
  "sha":"af5b13261899fb2c0db30abdd0af8b07cb44fdc5","merge_commit_sha":null,"squash_commit_sha":null,
  "user_notes_count":0,"discussion_locked":null,"should_remove_source_branch":null,"force_remove_source_branch":false,
  "web_url":"https://gitlab.com/ada/engine/-/merge_requests/1",
  "time_stats":{"time_estimate":0,"total_time_spent":0,"human_time_estimate":null,"human_total_time_spent":null}}]"#,
        ),
    )]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_find_commit_pulls());
    let list = block_on(gitlab.commit_pull_requests("t", "ada/engine", SHA)).unwrap();
    assert_eq!(
        rows(&list),
        vec![(1, "Add new file", ItemState::Merged, "test-branch")]
    );
}

#[test]
fn gitlab_finds_none_for_an_unknown_commit() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!(
            "https://gitlab.com/api/v4/projects/ada%2Fengine/repository/commits/{SHA}/merge_requests?per_page=100"
        ),
        json(404, r#"{"message":"404 Commit Not Found"}"#),
    )]);
    let list = block_on(GitLab::new(&client).commit_pull_requests("t", "ada/engine", SHA)).unwrap();
    assert_eq!(list, Vec::new());
}

const BITBUCKET_URL: &str = "https://api.bitbucket.org/2.0/repositories/analytical/engine/commit/6dcb09b5b57875f334f61aebed695e2e4193db5e/pullrequests?pagelen=10";

#[test]
fn bitbucket_lists_the_pull_requests_that_contain_a_commit() {
    // The list names each pull request by its id, title and links alone.
    let client = Recorded::new(vec![
        (
            Method::Get,
            BITBUCKET_URL,
            json(
                200,
                r#"{"pagelen":10,"page":1,"values":[{"type":"pullrequest","id":12,"title":"Faster sync",
  "links":{"self":{"href":"https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12"},"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/12"}}}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12",
            json(
                200,
                r#"{"type":"pullrequest","id":12,"title":"Faster sync","description":"Skips unchanged refs.","state":"MERGED","draft":false,
  "author":{"type":"user","display_name":"Ada Lovelace","nickname":"ada","uuid":"{a-1}"},
  "source":{"branch":{"name":"sync"},"commit":{"hash":"abc"},"repository":{"full_name":"analytical/engine"}},
  "destination":{"branch":{"name":"main"},"commit":{"hash":"def"},"repository":{"full_name":"analytical/engine"}},
  "comment_count":3,"created_on":"2026-11-10T09:00:00+00:00","updated_on":"2026-11-12T09:00:00+00:00",
  "links":{"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/12"}}}"#,
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_find_commit_pulls());
    let list = block_on(bitbucket.commit_pull_requests("t", "analytical/engine", SHA)).unwrap();
    assert_eq!(
        rows(&list),
        vec![(12, "Faster sync", ItemState::Merged, "sync")]
    );
}

#[test]
fn bitbucket_finds_none_before_it_has_indexed_the_commits() {
    let client = Recorded::new(vec![(
        Method::Get,
        BITBUCKET_URL,
        json(
            404,
            r#"{"type":"error","error":{"message":"Pull request commit links have not been indexed yet"}}"#,
        ),
    )]);
    let list =
        block_on(Bitbucket::new(&client).commit_pull_requests("t", "analytical/engine", SHA))
            .unwrap();
    assert_eq!(list, Vec::new());
}

#[test]
fn bitbucket_finds_none_while_it_is_indexing_the_commits() {
    let client = Recorded::new(vec![(Method::Get, BITBUCKET_URL, json(202, ""))]);
    let list =
        block_on(Bitbucket::new(&client).commit_pull_requests("t", "analytical/engine", SHA))
            .unwrap();
    assert_eq!(list, Vec::new());
}

#[test]
fn gitea_finds_the_pull_request_merged_as_a_commit() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!("https://codeberg.org/api/v1/repos/ada/engine/commits/{SHA}/pull"),
        json(
            200,
            r#"{"number":9,"title":"Squashed","body":"","user":{"id":2,"login":"grace","full_name":"Grace Hopper","avatar_url":null},"state":"closed","merged":true,"merged_at":"2026-11-12T09:00:00Z",
  "merge_commit_sha":"6dcb09b5b57875f334f61aebed695e2e4193db5e",
  "head":{"ref":"tidy","sha":"abc","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","repo":{"full_name":"ada/engine"}},
  "labels":[],"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z",
  "html_url":"https://codeberg.org/ada/engine/pulls/9"}"#,
        ),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_find_commit_pulls());
    let list = block_on(gitea.commit_pull_requests("t", "ada/engine", SHA)).unwrap();
    assert_eq!(
        rows(&list),
        vec![(9, "Squashed", ItemState::Merged, "tidy")]
    );
}

#[test]
fn gitea_finds_none_for_a_commit_no_pull_request_merged_as() {
    let client = Recorded::new(vec![(
        Method::Get,
        &format!("https://codeberg.org/api/v1/repos/ada/engine/commits/{SHA}/pull"),
        json(404, r#"{"message":"pull request does not exist"}"#),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let list = block_on(gitea.commit_pull_requests("t", "ada/engine", SHA)).unwrap();
    assert_eq!(list, Vec::new());
}

fn azure_pull(id: u64, title: &str, status: &str) -> String {
    format!(
        r#"{{"pullRequestId":{id},"status":"{status}","isDraft":false,"createdBy":{{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"}},"creationDate":"2026-11-01T16:28:08.8900118Z","title":"{title}","description":"","sourceRefName":"refs/heads/feature-{id}","targetRefName":"refs/heads/main","reviewers":[]}}"#
    )
}

#[test]
fn azure_devops_queries_the_pull_requests_a_commit_was_in_or_merged() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullrequestquery?api-version=7.1",
        json(
            200,
            &format!(
                r#"{{"queries":[{{"type":"commit","items":["{SHA}"]}},{{"type":"lastMergeCommit","items":["{SHA}"]}}],
  "results":[{{"{SHA}":[{},{}]}},{{"{SHA}":[{}]}}]}}"#,
                azure_pull(22, "A new feature", "completed"),
                azure_pull(23, "Still open", "active"),
                azure_pull(22, "A new feature", "completed"),
            ),
        ),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_find_commit_pulls());
    let list =
        block_on(azure.commit_pull_requests("pat", "fabrikam/Fiber Cloud/app", SHA)).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (22, "A new feature", ItemState::Merged, "feature-22"),
            (23, "Still open", ItemState::Open, "feature-23"),
        ]
    );
    assert_eq!(
        list[0].web_url,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app/pullrequest/22"
    );
    let sent = client.requests();
    let body: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(
        body["queries"],
        serde_json::json!([
            {"type": "commit", "items": [SHA]},
            {"type": "lastMergeCommit", "items": [SHA]},
        ])
    );
}
