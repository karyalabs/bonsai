//! Bringing a pull request's branch up to date with its base, and merging
//! it once its checks pass, against responses shaped like each host's
//! documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, GitHub, GitLab, Gitea, MergeMethod, MergeOptions, Method, Provider,
};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json};

#[test]
fn github_gitlab_and_gitea_update_a_pull_requests_branch() {
    let client = Recorded::new(vec![
        (
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/update-branch",
            json(202, r#"{"message":"Updating pull request branch."}"#),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7/rebase",
            json(202, r#"{"rebase_in_progress":true}"#),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/7/update",
            json(200, ""),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_update_branch());
    block_on(github.update_branch("t", "ada/engine", 7)).unwrap();
    block_on(GitLab::new(&client).update_branch("t", "team/engine", 7)).unwrap();
    block_on(Gitea::new(&client, "codeberg.org").update_branch("t", "ada/engine", 7)).unwrap();
    assert!(client.finished());
}

#[test]
fn bitbucket_says_it_cant_update_a_branch() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(!bitbucket.can_update_branch());
    let error = block_on(bitbucket.update_branch("t", "ada/engine", 7)).unwrap_err();
    assert!(error.to_string().contains("can't be updated"), "{error}");
}

#[test]
fn turns_auto_merge_on_and_off() {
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
                r#"{"data":{"enablePullRequestAutoMerge":{"clientMutationId":null}}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&github_client);
    assert!(github.can_auto_merge());
    block_on(github.set_auto_merge(
        "t",
        "ada/engine",
        7,
        Some(&MergeOptions::new(MergeMethod::Squash)),
    ))
    .unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&github_client.requests()[1].body).unwrap();
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("enablePullRequestAutoMerge")
    );
    assert_eq!(sent["variables"]["id"], "PR_7");
    assert_eq!(sent["variables"]["method"], "SQUASH");

    let client = Recorded::new(vec![
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(200, r#"{"iid":4}"#),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/cancel_merge_when_pipeline_succeeds",
            json(201, r#"{"iid":4}"#),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/7/merge",
            json(200, ""),
        ),
        (
            Method::Delete,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/7/merge",
            json(204, ""),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    block_on(gitlab.set_auto_merge(
        "t",
        "team/engine",
        4,
        Some(&MergeOptions::new(MergeMethod::Merge)),
    ))
    .unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["merge_when_pipeline_succeeds"], true);
    assert_eq!(sent["squash"], false);
    block_on(gitlab.set_auto_merge("t", "team/engine", 4, None)).unwrap();
    let gitea = Gitea::new(&client, "codeberg.org");
    block_on(gitea.set_auto_merge(
        "t",
        "ada/engine",
        7,
        Some(&MergeOptions::new(MergeMethod::Rebase)),
    ))
    .unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    assert_eq!(sent["Do"], "rebase");
    assert_eq!(sent["merge_when_checks_succeed"], true);
    block_on(gitea.set_auto_merge("t", "ada/engine", 7, None)).unwrap();
    assert!(client.finished());

    assert!(!Bitbucket::new(Offline).can_auto_merge());
}
