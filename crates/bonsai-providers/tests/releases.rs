//! Publishing a release for a tag on each provider.

mod recorded;

use bonsai_providers::{Bitbucket, GitHub, GitLab, Method, NewRelease, Provider};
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
