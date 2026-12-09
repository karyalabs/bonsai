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
fn bitbucket_lists_its_own_pulls_in_each_workspace() {
    let pull = |id: u64, repo: &str, updated: &str, draft: bool| {
        format!(
            r#"{{"type":"pullrequest","id":{id},"title":"Pull {id}","description":"","state":"OPEN","draft":{draft},
  "author":{{"type":"user","display_name":"Ada Lovelace","nickname":"ada","uuid":"{{a-1}}","account_id":"5f"}},
  "source":{{"branch":{{"name":"topic-{id}"}},"commit":{{"hash":"abc{id}"}},"repository":{{"full_name":"{repo}","type":"repository"}}}},
  "destination":{{"branch":{{"name":"main"}},"commit":{{"hash":"def"}},"repository":{{"full_name":"{repo}","type":"repository"}}}},
  "comment_count":2,"task_count":0,"close_source_branch":true,
  "created_on":"2026-12-01T09:00:00.000000+00:00","updated_on":"{updated}",
  "links":{{"html":{{"href":"https://bitbucket.org/{repo}/pull-requests/{id}"}}}}}}"#
        )
    };
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(
                200,
                r#"{"type":"user","username":"ada","display_name":"Ada Lovelace","uuid":"{a-1}","account_id":"5f"}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user/workspaces?pagelen=100",
            json(
                200,
                r#"{"pagelen":100,"page":1,"size":2,"values":[
  {"type":"workspace_access","administrator":true,"workspace":{"type":"workspace_base","slug":"ada","uuid":"{w-1}"}},
  {"type":"workspace_access","administrator":false,"workspace":{"type":"workspace_base","slug":"analytical","uuid":"{w-2}"}},
  {"type":"workspace_access","administrator":false,"workspace":{"type":"workspace_base","slug":"locked","uuid":"{w-3}"}}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/workspaces/ada/pullrequests/%7Ba-1%7D?state=OPEN&sort=-updated_on&pagelen=50",
            json(
                200,
                &format!(
                    r#"{{"pagelen":50,"page":1,"values":[{}]}}"#,
                    pull(3, "ada/notes", "2026-12-02T09:00:00.000000+00:00", false)
                ),
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/workspaces/analytical/pullrequests/%7Ba-1%7D?state=OPEN&sort=-updated_on&pagelen=50",
            json(
                200,
                &format!(
                    r#"{{"pagelen":50,"page":1,"values":[{}]}}"#,
                    pull(
                        12,
                        "analytical/engine",
                        "2026-12-03T09:00:00.000000+00:00",
                        true
                    )
                ),
            ),
        ),
        // A workspace that refuses doesn't hide the others' pull requests.
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/workspaces/locked/pullrequests/%7Ba-1%7D?state=OPEN&sort=-updated_on&pagelen=50",
            json(
                403,
                r#"{"type":"error","error":{"message":"Sign in with single sign-on."}}"#,
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_list_involved());
    assert!(!bitbucket.can_list_review_requests());
    let pulls = block_on(bitbucket.involved_pull_requests("t", Involvement::Authored)).unwrap();
    let rows: Vec<(&str, u64, ItemState)> = pulls
        .iter()
        .map(|p| (p.repository.as_str(), p.pull.number, p.pull.state))
        .collect();
    assert_eq!(
        rows,
        [
            ("analytical/engine", 12, ItemState::Draft),
            ("ada/notes", 3, ItemState::Open),
        ]
    );
    assert_eq!(pulls[1].pull.head, "topic-3");
    assert_eq!(pulls[1].pull.head_fork, None);
    assert!(client.finished());
    assert!(block_on(bitbucket.involved_pull_requests("t", Involvement::ReviewRequested)).is_err());
    assert!(
        block_on(Bitbucket::new(Offline).involved_pull_requests("t", Involvement::Authored))
            .is_err()
    );
}
