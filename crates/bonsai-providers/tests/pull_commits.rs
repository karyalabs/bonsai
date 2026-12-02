//! A pull request's commits, against responses shaped like the documented
//! ones.

mod recorded;

use bonsai_providers::{Bitbucket, GitHub, GitLab, Gitea, Method, Provider, PullCommit};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn rows(list: &[PullCommit]) -> Vec<(&str, &str, &str, &str)> {
    list.iter()
        .map(|c| {
            (
                c.sha.as_str(),
                c.title.as_str(),
                c.author.as_str(),
                c.created_at.as_str(),
            )
        })
        .collect()
}

const GITHUB_SHAPED: &str = r#"[
  {"sha":"aaa111","html_url":"https://example.test/commit/aaa111",
   "commit":{"message":"Add the sync bar\n\nWith a progress ring.","author":{"name":"Ada Lovelace","date":"2026-12-01T09:00:00Z"}},
   "author":{"login":"ada"}},
  {"sha":"bbb222","html_url":null,
   "commit":{"message":"Fix the spacing","author":{"name":"Grace Hopper","date":"2026-12-02T09:00:00Z"}},
   "author":null}
]"#;

#[test]
fn github_lists_a_pull_requests_commits() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/repos/ada/engine/pulls/42/commits?per_page=100",
        json(200, GITHUB_SHAPED),
    )]);
    let list = block_on(GitHub::new(&client).pull_commits("t", "ada/engine", 42)).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            ("aaa111", "Add the sync bar", "ada", "2026-12-01T09:00:00Z"),
            (
                "bbb222",
                "Fix the spacing",
                "Grace Hopper",
                "2026-12-02T09:00:00Z"
            ),
        ]
    );
    assert_eq!(
        list[0].web_url.as_deref(),
        Some("https://example.test/commit/aaa111")
    );
}

#[test]
fn gitea_lists_a_pull_requests_commits() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://codeberg.org/api/v1/repos/ada/engine/pulls/42/commits?limit=50",
        json(200, GITHUB_SHAPED),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let list = block_on(gitea.pull_commits("t", "ada/engine", 42)).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[1].author, "Grace Hopper");
}

#[test]
fn gitlab_lists_a_merge_requests_commits_oldest_first() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/42/commits?per_page=100",
        json(
            200,
            r#"[
  {"id":"bbb222","short_id":"bbb222","title":"Fix the spacing","message":"Fix the spacing\n",
   "author_name":"Grace Hopper","authored_date":"2026-12-02T09:00:00.000+00:00","web_url":"https://gitlab.com/ada/engine/-/commit/bbb222"},
  {"id":"aaa111","short_id":"aaa111","title":"Add the sync bar","message":"Add the sync bar",
   "author_name":"Ada Lovelace","authored_date":"2026-12-01T09:00:00.000+00:00"}
]"#,
        ),
    )]);
    let list = block_on(GitLab::new(&client).pull_commits("t", "ada/engine", 42)).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (
                "aaa111",
                "Add the sync bar",
                "Ada Lovelace",
                "2026-12-01T09:00:00.000+00:00"
            ),
            (
                "bbb222",
                "Fix the spacing",
                "Grace Hopper",
                "2026-12-02T09:00:00.000+00:00"
            ),
        ]
    );
    assert_eq!(list[0].web_url, None);
}

#[test]
fn bitbucket_lists_a_pull_requests_commits_oldest_first() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/42/commits?pagelen=100",
        json(
            200,
            r#"{"values":[
  {"hash":"bbb222","message":"Fix the spacing\n","date":"2026-12-02T09:00:00+00:00",
   "author":{"raw":"Grace Hopper <grace@example.com>"},
   "links":{"html":{"href":"https://bitbucket.org/ada/engine/commits/bbb222"}}},
  {"hash":"aaa111","message":"Add the sync bar","date":"2026-12-01T09:00:00+00:00",
   "author":{"raw":"Ada <ada@example.com>","user":{"display_name":"Ada Lovelace"}}}
]}"#,
        ),
    )]);
    let bitbucket = Bitbucket::new(&client);
    let list = block_on(bitbucket.pull_commits("t", "ada/engine", 42)).unwrap();
    assert_eq!(
        rows(&list),
        vec![
            (
                "aaa111",
                "Add the sync bar",
                "Ada Lovelace",
                "2026-12-01T09:00:00+00:00"
            ),
            (
                "bbb222",
                "Fix the spacing",
                "Grace Hopper",
                "2026-12-02T09:00:00+00:00"
            ),
        ]
    );
    assert_eq!(
        list[1].web_url.as_deref(),
        Some("https://bitbucket.org/ada/engine/commits/bbb222")
    );
}
