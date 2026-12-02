//! Open pull requests across all of an account's repositories, by how it
//! is involved, against responses shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, GitHub, GitLab, Gitea, Involvement, ItemState, Method, Provider,
};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json};

#[test]
fn github_searches_review_requests_and_authored_pulls() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/search/issues?q=is%3Apr%20is%3Aopen%20archived%3Afalse%20review-requested%3A%40me&sort=updated&order=desc&per_page=50",
            json(
                200,
                r#"{"total_count":2,"items":[
  {"number":42,"title":"Add the sync bar","body":null,"user":{"login":"grace","avatar_url":null},"state":"open",
   "labels":[{"name":"ui","color":"aabbcc"}],"assignees":[],"comments":3,"created_at":"2026-12-01T09:00:00Z",
   "updated_at":"2026-12-02T09:00:00Z","html_url":"https://github.com/ada/engine/pull/42",
   "pull_request":{"url":"x"},"repository_url":"https://api.github.com/repos/ada/engine","draft":false},
  {"number":7,"title":"WIP: faster graph","user":{"login":"linus"},"state":"open","created_at":"2026-11-30T09:00:00Z",
   "updated_at":"2026-12-01T09:00:00Z","html_url":"https://github.com/kernel/graph/pull/7",
   "pull_request":{"url":"y"},"repository_url":"https://api.github.com/repos/kernel/graph","draft":true}
]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/search/issues?q=is%3Apr%20is%3Aopen%20archived%3Afalse%20author%3A%40me&sort=updated&order=desc&per_page=50",
            json(200, r#"{"total_count":0,"items":[]}"#),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_list_involved());
    let pulls = block_on(github.involved_pull_requests("t", Involvement::ReviewRequested)).unwrap();
    let rows: Vec<(&str, u64, &str, ItemState)> = pulls
        .iter()
        .map(|p| {
            (
                p.repository.as_str(),
                p.pull.number,
                p.pull.author.username.as_str(),
                p.pull.state,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("ada/engine", 42, "grace", ItemState::Open),
            ("kernel/graph", 7, "linus", ItemState::Draft),
        ]
    );
    assert_eq!(pulls[0].pull.comments, Some(3));
    assert_eq!(
        pulls[0].pull.web_url,
        "https://github.com/ada/engine/pull/42"
    );
    assert_eq!(
        block_on(github.involved_pull_requests("t", Involvement::Authored)).unwrap(),
        Vec::new()
    );
}

#[test]
fn gitlab_lists_merge_requests_to_review_and_opened() {
    let mr = r#"{"iid":12,"title":"Tidy the pipeline","description":"","author":{"username":"grace","name":"Grace"},
  "state":"opened","draft":false,"source_branch":"tidy","target_branch":"main","labels":[],
  "created_at":"2026-12-01T09:00:00Z","updated_at":"2026-12-02T09:00:00Z",
  "web_url":"https://gitlab.com/group/sub/app/-/merge_requests/12","references":{"full":"group/sub/app!12"}}"#;
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/user",
            json(200, r#"{"username":"ada","name":"Ada","avatar_url":null}"#),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/merge_requests?state=opened&scope=all&reviewer_username=ada&order_by=updated_at&sort=desc&per_page=50",
            json(200, &format!("[{mr}]")),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/merge_requests?state=opened&scope=created_by_me&order_by=updated_at&sort=desc&per_page=50",
            json(200, "[]"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_list_involved());
    let pulls = block_on(gitlab.involved_pull_requests("t", Involvement::ReviewRequested)).unwrap();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].repository, "group/sub/app");
    assert_eq!(pulls[0].pull.number, 12);
    assert_eq!(pulls[0].pull.head, "tidy");
    assert_eq!(
        block_on(gitlab.involved_pull_requests("t", Involvement::Authored)).unwrap(),
        Vec::new()
    );
}

#[test]
fn gitea_searches_pulls_to_review_and_opened() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/issues/search?type=pulls&state=open&review_requested=true&limit=50",
            json(
                200,
                r#"[{"number":5,"title":"Port to Forgejo 9","body":"","user":{"id":2,"login":"grace"},"state":"open",
  "labels":[],"comments":1,"created_at":"2026-12-01T09:00:00Z","updated_at":"2026-12-02T09:00:00Z",
  "html_url":"https://codeberg.org/ada/engine/pulls/5","pull_request":{"draft":true,"merged":false},
  "repository":{"id":3,"name":"engine","owner":"ada","full_name":"ada/engine"}}]"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/issues/search?type=pulls&state=open&created=true&limit=50",
            json(200, "[]"),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_list_involved());
    let pulls = block_on(gitea.involved_pull_requests("t", Involvement::ReviewRequested)).unwrap();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].repository, "ada/engine");
    assert_eq!(pulls[0].pull.state, ItemState::Draft);
    assert_eq!(pulls[0].pull.author.username, "grace");
    assert_eq!(
        block_on(gitea.involved_pull_requests("t", Involvement::Authored)).unwrap(),
        Vec::new()
    );
}

#[test]
fn other_providers_say_they_cant() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(!bitbucket.can_list_involved());
    assert!(block_on(bitbucket.involved_pull_requests("t", Involvement::Authored)).is_err());
}
