//! Publishing a release for a tag on each provider.

mod recorded;

use bonsai_providers::{Bitbucket, GitHub, GitLab, Gitea, Method, NewRelease, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn release(draft: bool) -> NewRelease {
    NewRelease {
        tag: "v1.2.0".to_owned(),
        name: "Bonsai 1.2".to_owned(),
        body: "## Changes\n\n- Add export (abc1234)".to_owned(),
        draft,
        prerelease: true,
    }
}

#[test]
fn github_publishes_releases_with_draft_and_prerelease() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/releases",
        json(
            201,
            r#"{"tag_name":"v1.2.0","name":"Bonsai 1.2","html_url":"https://github.com/ada/engine/releases/tag/v1.2.0","draft":true}"#,
        ),
    )]);
    let github = GitHub::new(&client);
    assert!(github.supports_releases() && github.release_flags());
    let created = block_on(github.create_release("t", "ada/engine", &release(true))).unwrap();
    assert_eq!(created.tag, "v1.2.0");
    assert_eq!(
        created.web_url,
        "https://github.com/ada/engine/releases/tag/v1.2.0"
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["tag_name"], "v1.2.0");
    assert_eq!(sent["draft"], true);
    assert_eq!(sent["prerelease"], true);
}

#[test]
fn gitlab_publishes_releases_and_links_them() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/releases",
        json(
            201,
            r#"{"tag_name":"v1.2.0","name":"Bonsai 1.2","_links":{"self":"https://gitlab.com/ada/engine/-/releases/v1.2.0"}}"#,
        ),
    )]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.supports_releases() && !gitlab.release_flags());
    let created = block_on(gitlab.create_release("t", "ada/engine", &release(false))).unwrap();
    assert_eq!(
        created.web_url,
        "https://gitlab.com/ada/engine/-/releases/v1.2.0"
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["description"], "## Changes\n\n- Add export (abc1234)");
    assert!(sent.get("draft").is_none());
}

#[test]
fn bitbucket_has_no_releases() {
    let client = Recorded::new(Vec::new());
    let bitbucket = Bitbucket::new(&client);
    assert!(!bitbucket.supports_releases());
    let error = block_on(bitbucket.create_release("t", "ada/engine", &release(false))).unwrap_err();
    assert!(error.to_string().contains("no releases"));
}

#[test]
fn github_and_gitea_list_and_delete_releases() {
    let body = r###"[
  {"id":71,"tag_name":"v1.2.0","name":"Bonsai 1.2","body":"## Changes\n\n- Export","draft":false,"prerelease":true,
   "created_at":"2026-12-01T09:00:00Z","published_at":"2026-12-01T10:00:00Z","author":{"login":"ada"},
   "html_url":"https://github.com/ada/engine/releases/tag/v1.2.0",
   "assets":[{"name":"Bonsai.dmg","browser_download_url":"https://github.com/ada/engine/releases/download/v1.2.0/Bonsai.dmg","size":4200000,"download_count":12}]},
  {"id":70,"tag_name":"v1.1.0","name":"","body":null,"draft":true,"prerelease":false,
   "created_at":"2026-11-20T09:00:00Z","published_at":null,"author":null,
   "html_url":"https://github.com/ada/engine/releases/tag/v1.1.0","assets":[]}
]"###;
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/releases?per_page=30",
            json(200, body),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/releases/70",
            json(204, ""),
        ),
    ]);
    let github = GitHub::new(&client);
    let releases = block_on(github.releases("t", "ada/engine")).unwrap();
    assert_eq!(releases[0].name, "Bonsai 1.2");
    assert!(releases[0].prerelease);
    assert_eq!(releases[0].author.as_deref(), Some("ada"));
    assert_eq!(
        releases[0].published_at.as_deref(),
        Some("2026-12-01T10:00:00Z")
    );
    assert_eq!(releases[0].assets[0].downloads, Some(12));
    assert_eq!(releases[1].name, "v1.1.0");
    assert!(releases[1].draft);
    assert_eq!(
        releases[1].published_at.as_deref(),
        Some("2026-11-20T09:00:00Z")
    );
    block_on(github.delete_release("t", "ada/engine", &releases[1])).unwrap();
    assert!(client.finished());

    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/releases?limit=30",
            json(200, body),
        ),
        (
            Method::Delete,
            "https://codeberg.org/api/v1/repos/ada/engine/releases/71",
            json(204, ""),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let releases = block_on(gitea.releases("t", "ada/engine")).unwrap();
    block_on(gitea.delete_release("t", "ada/engine", &releases[0])).unwrap();
    assert!(client.finished());
}

#[test]
fn gitlab_lists_and_deletes_releases_by_tag() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/releases?per_page=30",
            json(
                200,
                r#"[{"tag_name":"v2.0.0","name":"Two","description":"Big one","released_at":"2026-12-01T09:00:00.000Z",
  "upcoming_release":false,"author":{"username":"ada"},
  "assets":{"count":1,"links":[{"name":"engine.tar.gz","url":"https://example.com/engine.tar.gz"}]},
  "_links":{"self":"https://gitlab.com/team/engine/-/releases/v2.0.0"}}]"#,
            ),
        ),
        (
            Method::Delete,
            "https://gitlab.com/api/v4/projects/team%2Fengine/releases/v2.0.0",
            json(200, "{}"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let releases = block_on(gitlab.releases("t", "team/engine")).unwrap();
    assert_eq!(releases[0].body, "Big one");
    assert_eq!(releases[0].assets[0].name, "engine.tar.gz");
    assert_eq!(releases[0].id, None);
    block_on(gitlab.delete_release("t", "team/engine", &releases[0])).unwrap();
    assert!(client.finished());
}
