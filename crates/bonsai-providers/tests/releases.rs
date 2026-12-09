//! Publishing a release for a tag on each provider.

mod recorded;

use std::sync::Mutex;

use bonsai_providers::{
    AssetUpload, Bitbucket, BoxFuture, FileBody, GitHub, GitLab, Gitea, HttpClient, Method,
    NewRelease, Provider, Release, ReleaseEdit, Request, Response,
};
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

fn edit(draft: bool) -> ReleaseEdit {
    ReleaseEdit {
        name: "Bonsai 1.2.1".to_owned(),
        body: "Fixed notes".to_owned(),
        draft,
        prerelease: false,
    }
}

fn published(id: Option<u64>) -> Release {
    Release {
        id,
        tag: "v1.2.0".to_owned(),
        name: "Bonsai 1.2".to_owned(),
        draft: true,
        ..Release::default()
    }
}

#[test]
fn github_and_gitea_edit_and_publish_drafts() {
    let answer = r#"{"id":71,"tag_name":"v1.2.0","name":"Bonsai 1.2.1","body":"Fixed notes","draft":false,"prerelease":false,
  "html_url":"https://github.com/ada/engine/releases/tag/v1.2.0",
  "upload_url":"https://uploads.github.com/repos/ada/engine/releases/71/assets{?name,label}"}"#;
    let client = Recorded::new(vec![(
        Method::Patch,
        "https://api.github.com/repos/ada/engine/releases/71",
        json(200, answer),
    )]);
    let github = GitHub::new(&client);
    let updated =
        block_on(github.update_release("t", "ada/engine", &published(Some(71)), &edit(false)))
            .unwrap();
    assert_eq!(updated.name, "Bonsai 1.2.1");
    assert!(!updated.draft);
    assert_eq!(
        updated.upload_url.as_deref(),
        Some("https://uploads.github.com/repos/ada/engine/releases/71/assets{?name,label}")
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["name"], "Bonsai 1.2.1");
    assert_eq!(sent["body"], "Fixed notes");
    assert_eq!(sent["draft"], false);
    assert_eq!(sent["prerelease"], false);

    let client = Recorded::new(vec![(
        Method::Patch,
        "https://codeberg.org/api/v1/repos/ada/engine/releases/71",
        json(200, answer),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    block_on(gitea.update_release("t", "ada/engine", &published(Some(71)), &edit(true))).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["draft"], true);

    // A release with no id can't be edited by it.
    let error = block_on(github.update_release("t", "ada/engine", &published(None), &edit(false)))
        .unwrap_err();
    assert!(error.to_string().contains("no id"));
}

#[test]
fn gitlab_edits_releases_by_tag_without_flags() {
    let client = Recorded::new(vec![(
        Method::Put,
        "https://gitlab.com/api/v4/projects/team%2Fengine/releases/v1.2.0",
        json(
            200,
            r#"{"tag_name":"v1.2.0","name":"Bonsai 1.2.1","description":"Fixed notes"}"#,
        ),
    )]);
    let gitlab = GitLab::new(&client);
    let updated =
        block_on(gitlab.update_release("t", "team/engine", &published(None), &edit(true))).unwrap();
    assert_eq!(updated.body, "Fixed notes");
    assert_eq!(
        updated.web_url,
        "https://gitlab.com/team/engine/-/releases/v1.2.0"
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["description"], "Fixed notes");
    assert!(sent.get("draft").is_none());
}

#[test]
fn only_github_generates_release_notes() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/releases/generate-notes",
        json(
            200,
            r###"{"name":"v1.2.0","body":"## What's Changed\n* Export by @ada in #12"}"###,
        ),
    )]);
    let github = GitHub::new(&client);
    assert!(github.can_generate_release_notes());
    let notes = block_on(github.generate_release_notes("t", "ada/engine", "v1.2.0")).unwrap();
    assert_eq!(notes, "## What's Changed\n* Export by @ada in #12");
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["tag_name"], "v1.2.0");

    let none = Recorded::new(Vec::new());
    assert!(!GitLab::new(&none).can_generate_release_notes());
    assert!(!Gitea::new(&none, "codeberg.org").can_generate_release_notes());
    assert!(!Bitbucket::new(&none).can_generate_release_notes());
    assert!(block_on(GitLab::new(&none).generate_release_notes("t", "a/b", "v1")).is_err());
}

/// The bytes of the file every upload test sends.
const ASSET_BYTES: [u8; 4] = [0, 159, 146, 150];

/// A release file on disk, for one test.
fn upload(test: &str) -> AssetUpload {
    let dir = std::env::temp_dir().join(format!("bonsai-asset-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Bonsai 1.2.dmg");
    std::fs::write(&path, ASSET_BYTES).unwrap();
    AssetUpload {
        name: "Bonsai 1.2.dmg".to_owned(),
        content_type: "application/x-apple-diskimage".to_owned(),
        path,
    }
}

/// A client that streams file bodies: it keeps the requests it got through
/// `upload`, and fails any that come through `send`.
#[derive(Default)]
struct Streaming(Mutex<Vec<Request>>);

impl HttpClient for &Streaming {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move { Err(format!("{} was not streamed", request.url)) })
    }

    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.0.lock().unwrap().push(request);
        Box::pin(async { Ok(json(201, ASSET)) })
    }
}

#[test]
fn assets_stream_from_disk_to_a_client_that_can() {
    let file = upload("stream");
    let client = Streaming::default();
    block_on(GitHub::new(&client).upload_release_asset(
        "t",
        "ada/engine",
        &published(Some(71)),
        file.clone(),
    ))
    .unwrap();
    block_on(Gitea::new(&client, "codeberg.org").upload_release_asset(
        "t",
        "ada/engine",
        &published(Some(71)),
        file.clone(),
    ))
    .unwrap();
    let sent = client.0.lock().unwrap().clone();
    // Nothing read into memory: the client gets the path.
    assert!(sent.iter().all(|r| r.body.is_empty()));
    assert_eq!(sent[0].file, Some(FileBody::Raw(file.path.clone())));
    assert_eq!(
        sent[0].header_value("Content-Type"),
        Some("application/x-apple-diskimage")
    );
    assert_eq!(
        sent[1].file,
        Some(FileBody::Multipart {
            field: "attachment".to_owned(),
            file_name: "Bonsai 1.2.dmg".to_owned(),
            content_type: "application/x-apple-diskimage".to_owned(),
            path: file.path.clone(),
        })
    );
    // The client sets the multipart Content-Type, which names its boundary.
    assert_eq!(sent[1].header_value("Content-Type"), None);
    assert_eq!(sent[1].header_value("Authorization"), Some("token t"));
    let _ = std::fs::remove_dir_all(file.path.parent().unwrap());
}

#[test]
fn an_unreadable_asset_is_an_error() {
    let client = Recorded::new(Vec::new());
    let mut file = upload("missing");
    let _ = std::fs::remove_dir_all(file.path.parent().unwrap());
    file.path = file.path.with_file_name("gone.dmg");
    let github = GitHub::new(&client);
    assert!(
        block_on(github.upload_release_asset("t", "ada/engine", &published(Some(71)), file))
            .is_err()
    );
    assert_eq!(client.requests().len(), 0);
}

const ASSET: &str = r#"{"name":"Bonsai.1.2.dmg","browser_download_url":"https://github.com/ada/engine/releases/download/v1.2.0/Bonsai.1.2.dmg","size":4,"download_count":0}"#;

#[test]
fn github_uploads_raw_assets_to_its_upload_server() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://uploads.github.com/repos/ada/engine/releases/71/assets?name=Bonsai%201.2.dmg",
            json(201, ASSET),
        ),
        // With no upload_url, the documented address for the id.
        (
            Method::Post,
            "https://uploads.github.com/repos/ada/engine/releases/71/assets?name=Bonsai%201.2.dmg",
            json(201, ASSET),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_upload_release_assets());
    let mut release = published(Some(71));
    release.upload_url = Some(
        "https://uploads.github.com/repos/ada/engine/releases/71/assets{?name,label}".to_owned(),
    );
    let file = upload("github");
    let asset =
        block_on(github.upload_release_asset("t", "ada/engine", &release, file.clone())).unwrap();
    assert_eq!(asset.name, "Bonsai.1.2.dmg");
    assert_eq!(asset.size, Some(4));
    let sent = &client.requests()[0];
    assert_eq!(sent.body, vec![0, 159, 146, 150]);
    assert_eq!(
        sent.header_value("Content-Type"),
        Some("application/x-apple-diskimage")
    );
    block_on(github.upload_release_asset("t", "ada/engine", &published(Some(71)), file.clone()))
        .unwrap();
    assert!(client.finished());
    let _ = std::fs::remove_dir_all(file.path.parent().unwrap());
}

#[test]
fn github_never_sends_the_token_to_another_upload_host() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://github.example.com/api/uploads/repos/ada/engine/releases/71/assets?name=Bonsai%201.2.dmg",
        json(201, ASSET),
    )]);
    let github = GitHub::enterprise(&client, "github.example.com");
    let mut release = published(Some(71));
    release.upload_url = Some("https://evil.example.net/assets{?name,label}".to_owned());
    block_on(github.upload_release_asset("t", "ada/engine", &release, upload("enterprise")))
        .unwrap();
    assert!(client.finished());
}

#[test]
fn gitea_uploads_assets_as_multipart() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://codeberg.org/api/v1/repos/ada/engine/releases/71/assets?name=Bonsai%201.2.dmg",
        json(201, ASSET),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_upload_release_assets());
    block_on(gitea.upload_release_asset("t", "ada/engine", &published(Some(71)), upload("gitea")))
        .unwrap();
    let sent = &client.requests()[0];
    let content_type = sent.header_value("Content-Type").unwrap();
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let boundary = content_type.rsplit('=').next().unwrap();
    assert!(
        sent.body
            .starts_with(format!("--{boundary}\r\n").as_bytes())
    );
    assert!(sent.body.windows(4).any(|w| w == [0, 159, 146, 150]));
    let head = String::from_utf8_lossy(&sent.body[..200.min(sent.body.len())]).into_owned();
    assert!(head.contains(r#"name="attachment"; filename="Bonsai 1.2.dmg""#));
}

#[test]
fn gitlab_uploads_assets_to_the_package_registry_and_links_them() {
    let package = "https://gitlab.com/api/v4/projects/team%2Fengine/packages/generic/engine/v1.2.0/Bonsai-1.2.dmg";
    let client = Recorded::new(vec![
        (
            Method::Put,
            package,
            json(201, r#"{"message":"201 Created"}"#),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/releases/v1.2.0/assets/links",
            json(
                201,
                &format!(
                    r#"{{"id":2,"name":"Bonsai 1.2.dmg","url":"{package}","direct_asset_url":"https://gitlab.com/team/engine/-/releases/v1.2.0/downloads/Bonsai-1.2.dmg","link_type":"package"}}"#
                ),
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_upload_release_assets());
    let file = upload("gitlab");
    // GitLab releases have no id; the tag names them.
    let asset =
        block_on(gitlab.upload_release_asset("t", "team/engine", &published(None), file.clone()))
            .unwrap();
    assert_eq!(asset.name, "Bonsai 1.2.dmg");
    assert_eq!(asset.url, package);
    let sent = client.requests();
    assert_eq!(sent[0].body, ASSET_BYTES.to_vec());
    assert_eq!(
        sent[0].header_value("Content-Type"),
        Some("application/x-apple-diskimage")
    );
    let link: serde_json::Value = serde_json::from_slice(&sent[1].body).unwrap();
    assert_eq!(
        link,
        serde_json::json!({"name": "Bonsai 1.2.dmg", "url": package, "link_type": "package"})
    );
    assert!(client.finished());
    let _ = std::fs::remove_dir_all(file.path.parent().unwrap());
}

#[test]
fn gitlab_streams_assets_from_disk() {
    let client = Streaming::default();
    let file = upload("gitlab-stream");
    // Only the package upload is a file; the link after it is not streamed,
    // so this client fails it.
    let _ = block_on(GitLab::new(&client).upload_release_asset(
        "t",
        "team/engine",
        &published(None),
        file.clone(),
    ));
    let _ = std::fs::remove_dir_all(file.path.parent().unwrap());
    let sent = client.0.lock().unwrap().clone();
    assert_eq!(sent[0].method, Method::Put);
    assert_eq!(sent[0].body.len(), 0);
    assert!(matches!(sent[0].file, Some(FileBody::Raw(_))));
    assert_eq!(sent[0].header_value("Authorization"), Some("Bearer t"));
}
