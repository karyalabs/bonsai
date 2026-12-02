//! Adding labels to a repository, against responses shaped like the
//! documented ones.

mod recorded;

use bonsai_providers::{Bitbucket, GitHub, GitLab, Gitea, Label, Method, Provider};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json};

fn bug() -> Label {
    Label {
        name: "bug".to_owned(),
        color: Some("d73a4a".to_owned()),
    }
}

/// A request body as JSON, so key order doesn't matter.
fn body(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn github_creates_labels() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/labels",
        json(201, r#"{"id":1,"name":"bug","color":"d73a4a"}"#),
    )]);
    let github = GitHub::new(&client);
    assert!(github.can_create_labels());
    let label = block_on(github.create_label("t", "ada/engine", "bug", "d73a4a")).unwrap();
    assert_eq!(label, bug());
    assert_eq!(
        body(&client.requests()[0].body),
        serde_json::json!({ "name": "bug", "color": "d73a4a" })
    );
    assert!(client.finished());
}

#[test]
fn gitlab_creates_labels() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/labels",
        json(201, r##"{"id":1,"name":"bug","color":"#d73a4a"}"##),
    )]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_create_labels());
    let label = block_on(gitlab.create_label("t", "ada/engine", "bug", "d73a4a")).unwrap();
    assert_eq!(label, bug());
    assert_eq!(
        body(&client.requests()[0].body),
        serde_json::json!({ "name": "bug", "color": "#d73a4a" })
    );
    assert!(client.finished());
}

#[test]
fn gitea_creates_labels() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://codeberg.org/api/v1/repos/ada/engine/labels",
        json(201, r#"{"id":1,"name":"bug","color":"d73a4a"}"#),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_create_labels());
    let label = block_on(gitea.create_label("t", "ada/engine", "bug", "d73a4a")).unwrap();
    assert_eq!(label, bug());
    assert!(client.finished());
}

#[test]
fn bitbucket_cant_create_labels() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(!bitbucket.can_create_labels());
    assert!(block_on(bitbucket.create_label("t", "ada/engine", "bug", "d73a4a")).is_err());
}
