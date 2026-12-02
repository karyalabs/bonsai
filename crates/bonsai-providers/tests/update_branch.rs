//! Bringing a pull request's branch up to date with its base, against
//! responses shaped like each host's documented ones.

mod recorded;

use bonsai_providers::{Bitbucket, GitHub, GitLab, Gitea, Method, Provider};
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
