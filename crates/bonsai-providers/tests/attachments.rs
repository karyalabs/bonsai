//! Attaching files to comments and descriptions, and reading the images
//! they show, on each provider.

mod recorded;

use std::sync::Mutex;

use bonsai_providers::{
    AssetUpload, AttachTo, AzureDevOps, Bitbucket, BoxFuture, Error, FileBody, GitHub, GitLab,
    Gitea, HttpClient, ItemKind, Method, Provider, Request, Response, attachment_markdown,
    path_on_host, url_on_host,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

/// A client that streams file bodies: it answers each request in turn and
/// keeps them, with whether each came through `upload`.
struct Streaming {
    answers: Mutex<Vec<Response>>,
    seen: Mutex<Vec<(Request, bool)>>,
}

impl Streaming {
    fn new(answers: Vec<Response>) -> Self {
        Self {
            answers: Mutex::new(answers.into_iter().rev().collect()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn sent(&self) -> Vec<(Request, bool)> {
        self.seen.lock().unwrap().clone()
    }

    fn answer(&self, request: Request, streamed: bool) -> BoxFuture<'_, Result<Response, String>> {
        self.seen.lock().unwrap().push((request, streamed));
        let next = self.answers.lock().unwrap().pop();
        Box::pin(async move { next.ok_or_else(|| "no more answers".to_owned()) })
    }
}

impl HttpClient for &Streaming {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.answer(request, false)
    }

    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.answer(request, true)
    }
}

/// A screenshot on disk, for one test.
fn screenshot(test: &str) -> AssetUpload {
    let dir = std::env::temp_dir().join(format!("bonsai-attach-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shot 1.png");
    std::fs::write(&path, [137, 80, 78, 71]).unwrap();
    AssetUpload {
        name: "shot 1.png".to_owned(),
        content_type: "image/png".to_owned(),
        path,
    }
}

fn clean(file: &AssetUpload) {
    let _ = std::fs::remove_dir_all(file.path.parent().unwrap());
}

#[test]
fn gitlab_uploads_to_the_project_and_uses_its_markdown() {
    let file = screenshot("gitlab");
    let client = Streaming::new(vec![json(
        201,
        r#"{"id":5,"alt":"shot 1","url":"/uploads/66dbcd21/shot%201.png","full_path":"/-/project/7/uploads/66dbcd21/shot%201.png","markdown":"![shot 1](/uploads/66dbcd21/shot%201.png)"}"#,
    )]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_upload_attachments(AttachTo::New(ItemKind::PullRequest)));
    assert!(gitlab.can_upload_attachments(AttachTo::Item(ItemKind::Issue, 3)));
    assert_eq!(gitlab.attachment_limit(), Some(100 * 1024 * 1024));
    let markdown = block_on(gitlab.upload_attachment(
        "t",
        "ada/engine",
        AttachTo::Item(ItemKind::PullRequest, 12),
        file.clone(),
    ))
    .unwrap();
    assert_eq!(markdown, "![shot 1](/uploads/66dbcd21/shot%201.png)");
    let (sent, streamed) = &client.sent()[0];
    assert!(streamed, "the file streams from disk");
    assert_eq!(sent.method, Method::Post);
    assert_eq!(
        sent.url,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/uploads"
    );
    assert_eq!(
        sent.file,
        Some(FileBody::Multipart {
            field: "file".to_owned(),
            file_name: "shot 1.png".to_owned(),
            content_type: "image/png".to_owned(),
            path: file.path.clone(),
        })
    );
    assert_eq!(sent.body.len(), 0);
    assert_eq!(sent.header_value("Authorization"), Some("Bearer t"));
    clean(&file);
}

#[test]
fn gitea_attaches_to_an_existing_issue_only() {
    let file = screenshot("gitea");
    let client = Streaming::new(vec![json(
        201,
        r#"{"id":6,"name":"shot 1.png","size":4,"download_count":0,"uuid":"0c1d","browser_download_url":"https://codeberg.org/attachments/0c1d"}"#,
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_upload_attachments(AttachTo::Item(ItemKind::PullRequest, 7)));
    assert!(!gitea.can_upload_attachments(AttachTo::New(ItemKind::Issue)));
    let markdown = block_on(gitea.upload_attachment(
        "t",
        "ada/engine",
        AttachTo::Item(ItemKind::PullRequest, 7),
        file.clone(),
    ))
    .unwrap();
    assert_eq!(
        markdown,
        "![shot 1.png](https://codeberg.org/attachments/0c1d)"
    );
    let (sent, streamed) = &client.sent()[0];
    assert!(streamed);
    // A pull request is an issue to Gitea: its number is the index.
    assert_eq!(
        sent.url,
        "https://codeberg.org/api/v1/repos/ada/engine/issues/7/assets?name=shot%201.png"
    );
    assert!(matches!(
        &sent.file,
        Some(FileBody::Multipart { field, .. }) if field == "attachment"
    ));
    assert_eq!(sent.header_value("Authorization"), Some("token t"));
    // Nothing to attach to yet: nothing is sent.
    let error = block_on(gitea.upload_attachment(
        "t",
        "ada/engine",
        AttachTo::New(ItemKind::Issue),
        file.clone(),
    ))
    .unwrap_err();
    assert!(matches!(error, Error::Rejected(_)));
    assert_eq!(client.sent().len(), 1);
    clean(&file);
}

#[test]
fn azure_attaches_to_pull_requests_and_work_items() {
    let file = screenshot("azure");
    let client = Streaming::new(vec![
        json(
            201,
            r#"{"id":3,"displayName":"shot 1.png","url":"https://dev.azure.com/fabrikam/_apis/git/repositories/r1/pullRequests/12/attachments/shot%201.png"}"#,
        ),
        json(
            201,
            r#"{"id":"a5ce","url":"https://dev.azure.com/fabrikam/_apis/wit/attachments/a5ce?fileName=shot%201.png"}"#,
        ),
        json(
            201,
            r#"{"id":"b6df","url":"https://dev.azure.com/fabrikam/_apis/wit/attachments/b6df?fileName=shot%201.png"}"#,
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert!(azure.can_upload_attachments(AttachTo::New(ItemKind::PullRequest)));
    assert_eq!(azure.attachment_limit(), Some(130 * 1024 * 1024));
    let pull = block_on(azure.upload_attachment(
        "t",
        "fabrikam/Fiber/engine",
        AttachTo::Item(ItemKind::PullRequest, 12),
        file.clone(),
    ))
    .unwrap();
    assert_eq!(
        pull,
        "![shot 1.png](https://dev.azure.com/fabrikam/_apis/git/repositories/r1/pullRequests/12/attachments/shot%201.png)"
    );
    let work_item = block_on(azure.upload_attachment(
        "t",
        "fabrikam/Fiber/engine",
        AttachTo::Item(ItemKind::Issue, 40),
        file.clone(),
    ))
    .unwrap();
    assert!(work_item.contains("/_apis/wit/attachments/a5ce"));
    // A pull request being written links a work item attachment.
    block_on(azure.upload_attachment(
        "t",
        "fabrikam/Fiber/engine",
        AttachTo::New(ItemKind::PullRequest),
        file.clone(),
    ))
    .unwrap();
    let sent = client.sent();
    assert!(sent.iter().all(|(_, streamed)| *streamed));
    assert_eq!(
        sent[0].0.url,
        "https://dev.azure.com/fabrikam/Fiber/_apis/git/repositories/engine/pullRequests/12/attachments/shot%201.png?api-version=7.1"
    );
    assert_eq!(
        sent[1].0.url,
        "https://dev.azure.com/fabrikam/Fiber/_apis/wit/attachments?fileName=shot%201.png&api-version=7.1"
    );
    assert_eq!(sent[2].0.url, sent[1].0.url);
    for (request, _) in &sent {
        assert_eq!(request.file, Some(FileBody::Raw(file.path.clone())));
        assert_eq!(
            request.header_value("Content-Type"),
            Some("application/octet-stream")
        );
    }
    clean(&file);
}

#[test]
fn github_and_bitbucket_have_no_upload_api() {
    let file = screenshot("none");
    let client = Recorded::new(Vec::new());
    let github = GitHub::new(&client);
    let bitbucket = Bitbucket::new(&client);
    for provider in [&github as &dyn Provider, &bitbucket] {
        assert!(!provider.can_upload_attachments(AttachTo::Item(ItemKind::PullRequest, 1)));
        assert!(!provider.can_upload_attachments(AttachTo::New(ItemKind::Issue)));
        assert!(
            block_on(provider.upload_attachment(
                "t",
                "ada/engine",
                AttachTo::Item(ItemKind::PullRequest, 1),
                file.clone()
            ))
            .is_err()
        );
    }
    assert_eq!(client.requests().len(), 0);
    clean(&file);
}

#[test]
fn markdown_for_an_upload_shows_images_and_links_other_files() {
    assert_eq!(
        attachment_markdown("shot.PNG", "https://h/a/shot.PNG"),
        "![shot.PNG](https://h/a/shot.PNG)"
    );
    assert_eq!(
        attachment_markdown("build [1]_log.txt", "https://h/a/b"),
        r"[build \[1\]\_log.txt](https://h/a/b)"
    );
    assert_eq!(
        attachment_markdown("a b.pdf", "https://h/a b.pdf"),
        "[a b.pdf](<https://h/a b.pdf>)"
    );
    assert!(url_on_host("https://GitLab.com/x", "gitlab.com"));
    assert!(url_on_host(
        "https://git.example.com:3000/a",
        "git.example.com:3000"
    ));
    assert!(!url_on_host("https://gitlab.com.evil.net/x", "gitlab.com"));
    assert!(!url_on_host("https://evil.net/?gitlab.com", "gitlab.com"));
    assert!(!url_on_host("/uploads/x", "gitlab.com"));
}

fn image(body: &[u8]) -> Response {
    Response {
        status: 200,
        headers: vec![("Content-Type".into(), "image/png".into())],
        body: body.to_vec(),
    }
}

#[test]
fn gitlab_reads_its_uploads_through_the_api() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/uploads/66dbcd21/shot%201.png",
            image(b"png"),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/7/uploads/9f/x.png",
            image(b"png2"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let bytes = block_on(gitlab.fetch_image(
        "t",
        "ada/engine",
        "https://gitlab.com/ada/engine/uploads/66dbcd21/shot%201.png",
    ))
    .unwrap();
    assert_eq!(bytes, b"png");
    assert_eq!(
        client.requests()[0].header_value("Authorization"),
        Some("Bearer t")
    );
    block_on(gitlab.fetch_image(
        "t",
        "ada/engine",
        "https://gitlab.com/-/project/7/uploads/9f/x.png",
    ))
    .unwrap();
    // Another host never gets the token, or any request.
    assert_eq!(
        block_on(gitlab.fetch_image(
            "t",
            "ada/engine",
            "https://evil.net/ada/engine/uploads/1/x.png"
        )),
        Err(Error::NotFound)
    );
    assert!(client.finished());
}

#[test]
fn gitea_azure_and_github_read_only_their_own_images() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/attachments/0c1d",
            image(b"gitea"),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/wit/attachments/a5ce?fileName=x.png",
            image(b"azure"),
        ),
        (
            Method::Get,
            "https://github.com/user-attachments/assets/1234",
            image(b"github"),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert_eq!(
        block_on(gitea.fetch_image("t", "ada/engine", "https://codeberg.org/attachments/0c1d")),
        Ok(b"gitea".to_vec())
    );
    assert!(block_on(gitea.fetch_image("t", "ada/engine", "https://imgur.com/x.png")).is_err());
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert_eq!(
        block_on(azure.fetch_image(
            "t",
            "fabrikam/Fiber/engine",
            "https://dev.azure.com/fabrikam/_apis/wit/attachments/a5ce?fileName=x.png"
        )),
        Ok(b"azure".to_vec())
    );
    // A web page would want a browser's sign-in.
    assert!(
        block_on(azure.fetch_image(
            "t",
            "fabrikam/Fiber/engine",
            "https://dev.azure.com/fabrikam/Fiber/_git/engine"
        ))
        .is_err()
    );
    let github = GitHub::new(&client);
    assert_eq!(
        block_on(github.fetch_image(
            "t",
            "ada/engine",
            "https://github.com/user-attachments/assets/1234"
        )),
        Ok(b"github".to_vec())
    );
    assert!(
        block_on(github.fetch_image("t", "ada/engine", "https://github.com/ada/engine")).is_err()
    );
    let requests = client.requests();
    assert_eq!(requests[0].header_value("Authorization"), Some("token t"));
    assert!(requests[1].header_value("Authorization").is_some());
    // GitHub's attachments are read without the token.
    assert_eq!(requests[2].header_value("Authorization"), None);
    assert!(client.finished());
    let bitbucket = Bitbucket::new(&client);
    assert!(
        block_on(bitbucket.fetch_image("t", "ada/engine", "https://bitbucket.org/x.png")).is_err()
    );
}

#[test]
fn only_https_addresses_written_plainly_are_on_a_host() {
    // Plain HTTP would send the token in the clear.
    assert!(!url_on_host("http://gitlab.com/x", "gitlab.com"));
    // Another user, port or spelling is another host.
    assert!(!url_on_host("https://gitlab.com@evil.net/x", "gitlab.com"));
    assert!(!url_on_host(
        "https://evil.net\\@gitlab.com/x",
        "gitlab.com"
    ));
    assert!(!url_on_host("https://gitlab.com:8443/x", "gitlab.com"));
    assert!(!url_on_host(
        "https://gitlab.com\\.evil.net/x",
        "gitlab.com"
    ));
    assert!(!url_on_host("https://gitlab.com /x", "gitlab.com"));
    // A path that resolves to another isn't the one checked.
    assert!(!url_on_host("https://gitlab.com/a/../b", "gitlab.com"));
    assert!(!url_on_host("https://gitlab.com/a/%2E%2e/b", "gitlab.com"));
    assert!(!url_on_host("https://gitlab.com/a/./b", "gitlab.com"));
    assert!(!url_on_host("https://gitlab.com/a\\b", "gitlab.com"));
    assert_eq!(
        path_on_host("https://gitlab.com/a/b.png?x=/../#y", "gitlab.com"),
        Some("/a/b.png")
    );
}

#[test]
fn the_token_goes_only_to_attachments() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/ada/engine/-/raw/main/logo.png",
            image(b"logo"),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/user/emails",
            image(b"api"),
        ),
        (
            Method::Get,
            "https://codeberg.org/ada/engine/raw/branch/main/logo.png",
            image(b"raw"),
        ),
        (
            Method::Get,
            "https://codeberg.org/ada/engine/attachments/0c1d-22",
            image(b"attached"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let read = |url: &str| block_on(gitlab.fetch_image("t", "ada/engine", url));
    // The host's other images are read as anyone can.
    assert!(read("https://gitlab.com/ada/engine/-/raw/main/logo.png").is_ok());
    assert!(read("https://gitlab.com/api/v4/user/emails").is_ok());
    // An address that would leave the uploads, or the host's HTTPS, is
    // not asked for at all.
    for url in [
        "https://gitlab.com/-/project/../uploads/9f/x.png",
        "https://gitlab.com/ada/engine/uploads/../x.png",
        "https://gitlab.com/ada/engine/uploads/9f/..",
        "http://gitlab.com/ada/engine/uploads/9f/x.png",
    ] {
        assert_eq!(read(url), Err(Error::NotFound), "{url}");
    }
    let gitea = Gitea::new(&client, "codeberg.org");
    let read = |url: &str| block_on(gitea.fetch_image("t", "ada/engine", url));
    assert!(read("https://codeberg.org/ada/engine/raw/branch/main/logo.png").is_ok());
    assert!(read("https://codeberg.org/ada/engine/attachments/0c1d-22").is_ok());
    assert!(read("http://codeberg.org/attachments/0c1d").is_err());
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    for url in [
        // Not an attachment, though it names the API.
        "https://dev.azure.com/fabrikam/_apis/projects",
        "https://dev.azure.com/fabrikam/Fiber?x=/_apis/wit/attachments/1",
        "https://dev.azure.com/fabrikam/_apis/wit/attachments/../../projects",
        "http://dev.azure.com/fabrikam/_apis/wit/attachments/a5ce",
    ] {
        assert!(
            block_on(azure.fetch_image("t", "fabrikam/Fiber/engine", url)).is_err(),
            "{url}"
        );
    }
    let requests = client.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].header_value("Authorization"), None);
    assert_eq!(requests[1].header_value("Authorization"), None);
    assert_eq!(requests[2].header_value("Authorization"), None);
    assert_eq!(requests[3].header_value("Authorization"), Some("token t"));
    // Each is given up on past the most an image may be.
    assert!(
        requests
            .iter()
            .all(|r| r.max_response == Some(20 * 1024 * 1024))
    );
    assert!(client.finished());
}
