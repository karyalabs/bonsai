//! CI run artifacts and annotations on GitHub, Gitea and Forgejo Actions,
//! GitLab pipelines and Azure Pipelines, against responses shaped like
//! their documented ones.

mod recorded;

use bonsai_providers::{
    AnnotationLevel, AzureDevOps, Bitbucket, CiArtifact, GitHub, GitLab, Gitea, Method, Provider,
    Response,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

const GITHUB_ARTIFACTS: &str = r#"{"total_count":2,"artifacts":[
  {"id":11,"node_id":"MDg6QXJ0aWZhY3QxMQ==","name":"test-results","size_in_bytes":556,
   "url":"https://api.github.com/repos/ada/engine/actions/artifacts/11",
   "archive_download_url":"https://api.github.com/repos/ada/engine/actions/artifacts/11/zip",
   "expired":false,"created_at":"2026-12-01T09:05:00Z","expires_at":"2027-03-01T09:05:00Z",
   "updated_at":"2026-12-01T09:05:00Z","digest":"sha256:cfc3236bdad15b5898bca8408945c9e19e1917da8704adc20eaa618444290a8c",
   "workflow_run":{"id":10,"repository_id":1296269,"head_repository_id":1296269,"head_branch":"main","head_sha":"def456"}},
  {"id":13,"node_id":"MDg6QXJ0aWZhY3QxMw==","name":"coverage","size_in_bytes":1048576,
   "url":"https://api.github.com/repos/ada/engine/actions/artifacts/13",
   "archive_download_url":"https://api.github.com/repos/ada/engine/actions/artifacts/13/zip",
   "expired":true,"created_at":"2026-08-01T09:05:00Z","expires_at":"2026-11-01T09:05:00Z",
   "updated_at":"2026-08-01T09:05:00Z",
   "workflow_run":{"id":10,"repository_id":1296269,"head_repository_id":1296269,"head_branch":"main","head_sha":"def456"}}
]}"#;

/// An empty folder for one test's downloads.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("bonsai-ci-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn github_lists_and_downloads_run_artifacts() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs/10/artifacts?per_page=100",
            json(200, GITHUB_ARTIFACTS),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/artifacts/11/zip",
            with_header(
                Response {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/zip".into())],
                    body: b"PK\x03\x04results".to_vec(),
                },
                "Content-Length",
                "11",
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/artifacts/13/zip",
            json(
                410,
                r#"{"message":"Artifact has expired","documentation_url":"https://docs.github.com/rest/actions/artifacts#download-an-artifact","status":"410"}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_list_artifacts());
    let artifacts = block_on(github.ci_artifacts("t", "ada/engine", 10)).unwrap();
    assert_eq!(
        artifacts,
        [
            CiArtifact {
                id: "11".into(),
                name: "test-results".into(),
                size: Some(556),
                expired: false,
                expires_at: Some("2027-03-01T09:05:00Z".into()),
                file_name: "test-results.zip".into(),
                download_url: None,
            },
            CiArtifact {
                id: "13".into(),
                name: "coverage".into(),
                size: Some(1_048_576),
                expired: true,
                expires_at: Some("2026-11-01T09:05:00Z".into()),
                file_name: "coverage.zip".into(),
                download_url: None,
            },
        ]
    );
    let dir = scratch("github");
    let dest = dir.join("test-results.zip");
    block_on(github.download_ci_artifact("t", "ada/engine", &artifacts[0], &dest)).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"PK\x03\x04results");
    let expired = dir.join("coverage.zip");
    let error = block_on(github.download_ci_artifact("t", "ada/engine", &artifacts[1], &expired))
        .unwrap_err();
    assert!(error.to_string().contains("expired"), "{error}");
    assert!(!expired.exists());
    let _ = std::fs::remove_dir_all(&dir);
    let requests = client.requests();
    assert_eq!(
        requests[1].header_value("Authorization"),
        Some("Bearer t"),
        "the API request carries the token; curl drops it on the redirect"
    );
    assert!(client.finished());
}

#[test]
fn github_reads_annotations_on_failed_jobs() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs/10/jobs?per_page=100",
            json(
                200,
                r#"{"total_count":3,"jobs":[
  {"id":399444496,"run_id":10,"name":"lint","status":"completed","conclusion":"success",
   "html_url":"https://github.com/ada/engine/actions/runs/10/job/399444496",
   "check_run_url":"https://api.github.com/repos/ada/engine/check-runs/399444496"},
  {"id":399444497,"run_id":10,"name":"test (macos)","status":"completed","conclusion":"failure",
   "html_url":"https://github.com/ada/engine/actions/runs/10/job/399444497",
   "check_run_url":"https://api.github.com/repos/ada/engine/check-runs/399444500"},
  {"id":399444498,"run_id":10,"name":"deploy","status":"completed","conclusion":"skipped",
   "html_url":"https://github.com/ada/engine/actions/runs/10/job/399444498",
   "check_run_url":"https://api.github.com/repos/ada/engine/check-runs/399444498"}
]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/check-runs/399444500/annotations?per_page=100",
            json(
                200,
                r#"[
  {"path":"src/sync.rs","blob_href":"https://github.com/ada/engine/blob/def456/src/sync.rs",
   "start_line":42,"end_line":42,"start_column":9,"end_column":21,"annotation_level":"failure",
   "title":"","message":"mismatched types: expected `u64`, found `i32`","raw_details":""},
  {"path":"src/lib.rs","blob_href":"https://github.com/ada/engine/blob/def456/src/lib.rs",
   "start_line":7,"end_line":9,"start_column":null,"end_column":null,"annotation_level":"warning",
   "title":"unused import","message":"unused import: `std::fmt`","raw_details":null},
  {"path":".github","blob_href":"https://github.com/ada/engine/blob/def456/.github",
   "start_line":1,"end_line":1,"start_column":null,"end_column":null,"annotation_level":"failure",
   "title":"","message":"Process completed with exit code 101.","raw_details":null}
]"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_read_annotations());
    let annotations = block_on(github.ci_annotations("t", "ada/engine", 10)).unwrap();
    assert_eq!(annotations.len(), 3);
    assert!(annotations.iter().all(|a| a.job == "399444497"));
    assert_eq!(annotations[0].path, "src/sync.rs");
    assert_eq!(annotations[0].start_line, 42);
    assert_eq!(annotations[0].level, AnnotationLevel::Failure);
    assert_eq!(annotations[0].title, None);
    assert_eq!(annotations[1].level, AnnotationLevel::Warning);
    assert_eq!((annotations[1].start_line, annotations[1].end_line), (7, 9));
    assert_eq!(annotations[1].title.as_deref(), Some("unused import"));
    assert_eq!(
        annotations[2].message,
        "Process completed with exit code 101."
    );
    assert!(client.finished());
}

#[test]
fn gitlab_lists_and_downloads_job_artifacts() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/500/jobs?per_page=100",
            json(
                200,
                r#"[
  {"id":8,"name":"build:macos","status":"success","stage":"build","web_url":"https://gitlab.com/team/engine/-/jobs/8",
   "artifacts_file":{"filename":"artifacts.zip","size":1000},
   "artifacts":[{"file_type":"archive","size":1000,"filename":"artifacts.zip","file_format":"zip"},
                {"file_type":"metadata","size":186,"filename":"metadata.gz","file_format":"gzip"}],
   "artifacts_expire_at":"2026-12-31T17:54:27.895Z"},
  {"id":9,"name":"test","status":"failed","stage":"test","web_url":"https://gitlab.com/team/engine/-/jobs/9",
   "artifacts":[],"artifacts_expire_at":null}
]"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/jobs/8/artifacts",
            Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/zip".into())],
                body: b"PK\x03\x04build".to_vec(),
            },
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_list_artifacts());
    assert!(!gitlab.can_read_annotations());
    let artifacts = block_on(gitlab.ci_artifacts("t", "team/engine", 500)).unwrap();
    assert_eq!(
        artifacts,
        [CiArtifact {
            id: "8".into(),
            name: "build:macos".into(),
            size: Some(1000),
            expired: false,
            expires_at: Some("2026-12-31T17:54:27.895Z".into()),
            file_name: "build-macos-artifacts.zip".into(),
            download_url: None,
        }]
    );
    let dir = scratch("gitlab");
    let dest = dir.join("a.zip");
    block_on(gitlab.download_ci_artifact("t", "team/engine", &artifacts[0], &dest)).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"PK\x03\x04build");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(client.finished());
}

#[test]
fn bitbucket_has_no_artifacts_or_annotations() {
    let client = Recorded::new(Vec::new());
    let bitbucket = Bitbucket::new(&client);
    assert!(!bitbucket.can_list_artifacts());
    assert!(!bitbucket.can_read_annotations());
    assert!(client.finished());
}

/// A host can name an artifact anything; the file name offered for it never
/// names another folder or a hidden file.
#[test]
fn artifact_file_names_stay_in_the_chosen_folder() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs/10/artifacts?per_page=100",
            json(
                200,
                r#"{"artifacts":[{"id":1,"name":"../../x"},{"id":2,"name":"/etc/a\nb"},
                   {"id":3,"name":".."},{"id":4,"name":"test results (macOS)"}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/500/jobs?per_page=100",
            json(
                200,
                r#"[{"id":8,"name":"../up","status":"success",
                     "artifacts_file":{"filename":"a./../../x","size":1}},
                    {"id":9,"name":"docs","status":"success",
                     "artifacts_file":{"filename":"site.tar.gz","size":1}}]"#,
            ),
        ),
    ]);
    let names = |artifacts: Vec<CiArtifact>| -> Vec<String> {
        artifacts.into_iter().map(|a| a.file_name).collect()
    };
    let github = names(block_on(GitHub::new(&client).ci_artifacts("t", "ada/engine", 10)).unwrap());
    assert_eq!(
        github,
        [
            "artifact.zip",
            "x.zip",
            "etc-a-b.zip",
            "test results (macOS).zip"
        ]
    );
    let gitlab =
        names(block_on(GitLab::new(&client).ci_artifacts("t", "team/engine", 500)).unwrap());
    assert_eq!(gitlab, ["up-artifacts.zip", "docs-artifacts.gz"]);
    for name in github.iter().chain(&gitlab) {
        assert!(!name.contains(['/', '\\']) && !name.starts_with('.'));
    }
    assert!(client.finished());
}

/// A page of `GITHUB_ARTIFACTS`-shaped JSON holding one artifact.
fn github_artifact_page(id: u64, name: &str) -> String {
    format!(
        r#"{{"total_count":250,"artifacts":[{{"id":{id},"name":"{name}","size_in_bytes":1,"expired":false,"expires_at":null}}]}}"#
    )
}

#[test]
fn github_follows_artifact_pages_on_its_own_api_only() {
    let first = "https://api.github.com/repos/ada/engine/actions/runs/10/artifacts?per_page=100";
    let second =
        "https://api.github.com/repositories/1296269/actions/runs/10/artifacts?per_page=100&page=2";
    let client = Recorded::new(vec![
        (
            Method::Get,
            first,
            with_header(
                json(200, &github_artifact_page(1, "b")),
                "Link",
                &format!(r#"<{second}>; rel="next", <{second}>; rel="last""#),
            ),
        ),
        (
            Method::Get,
            second,
            // A next page on another host is never asked for, so the token
            // stays on the API.
            with_header(
                json(200, &github_artifact_page(2, "a")),
                "Link",
                r#"<https://evil.example/artifacts?page=3>; rel="next""#,
            ),
        ),
    ]);
    let artifacts = block_on(GitHub::new(&client).ci_artifacts("t", "ada/engine", 10)).unwrap();
    let names: Vec<_> = artifacts.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert!(client.finished());
}

#[test]
fn github_reads_at_most_ten_pages_of_a_list() {
    let page = |n: u32| {
        format!(
            "https://api.github.com/repos/ada/engine/actions/runs/10/artifacts?per_page=100&page={n}"
        )
    };
    let mut script = Vec::new();
    let urls: Vec<String> = std::iter::once(
        "https://api.github.com/repos/ada/engine/actions/runs/10/artifacts?per_page=100".to_owned(),
    )
    .chain((2..=10).map(page))
    .collect();
    for (n, url) in urls.iter().enumerate() {
        let next = page(u32::try_from(n).unwrap() + 2);
        script.push((
            Method::Get,
            url.as_str(),
            with_header(
                json(200, &github_artifact_page(n as u64, &format!("a{n:02}"))),
                "Link",
                &format!(r#"<{next}>; rel="next""#),
            ),
        ));
    }
    let client = Recorded::new(script);
    let artifacts = block_on(GitHub::new(&client).ci_artifacts("t", "ada/engine", 10)).unwrap();
    assert_eq!(artifacts.len(), 10);
    // The eleventh page, which the tenth links to, is never asked for.
    assert!(client.finished());
    assert_eq!(client.requests().len(), 10);
}

#[test]
fn github_follows_annotation_pages() {
    let annotation = |line: u32| {
        format!(
            r#"[{{"path":"src/a.rs","start_line":{line},"end_line":{line},"annotation_level":"failure","title":"","message":"m{line}"}}]"#
        )
    };
    let first = "https://api.github.com/repos/ada/engine/check-runs/7/annotations?per_page=100";
    let second =
        "https://api.github.com/repos/ada/engine/check-runs/7/annotations?per_page=100&page=2";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs/10/jobs?per_page=100",
            json(
                200,
                r#"{"total_count":1,"jobs":[{"id":7,"run_id":10,"name":"test","status":"completed","conclusion":"failure",
   "check_run_url":"https://api.github.com/repos/ada/engine/check-runs/7"}]}"#,
            ),
        ),
        (
            Method::Get,
            first,
            with_header(
                json(200, &annotation(1)),
                "Link",
                &format!(r#"<{second}>; rel="next""#),
            ),
        ),
        (Method::Get, second, json(200, &annotation(2))),
    ]);
    let annotations = block_on(GitHub::new(&client).ci_annotations("t", "ada/engine", 10)).unwrap();
    let lines: Vec<_> = annotations.iter().map(|a| a.start_line).collect();
    assert_eq!(lines, [1, 2]);
    assert!(client.finished());
}

#[test]
fn gitlab_follows_pipeline_job_pages_on_its_own_api_only() {
    let job = |id: u64| {
        format!(
            r#"[{{"id":{id},"name":"build {id}","status":"success","artifacts_file":{{"filename":"artifacts.zip","size":1}},"artifacts_expire_at":null}}]"#
        )
    };
    let first = "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/500/jobs?per_page=100";
    let second =
        "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/500/jobs?page=2&per_page=100";
    let client = Recorded::new(vec![
        (
            Method::Get,
            first,
            with_header(
                json(200, &job(1)),
                "Link",
                &format!(r#"<{second}>; rel="next", <{second}>; rel="last""#),
            ),
        ),
        (
            Method::Get,
            second,
            with_header(
                json(200, &job(2)),
                "Link",
                r#"<https://gitlab.example.com/api/v4/projects/1/pipelines/500/jobs?page=3>; rel="next""#,
            ),
        ),
    ]);
    let artifacts = block_on(GitLab::new(&client).ci_artifacts("t", "team/engine", 500)).unwrap();
    let ids: Vec<_> = artifacts.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["1", "2"]);
    assert!(client.finished());
}

/// `_apis/build/builds/{id}/artifacts`: a file container and a pipeline
/// artifact, shaped like Azure DevOps' answers (the container's link on the
/// API, the pipeline artifact's on Azure Artifacts' storage).
const AZURE_ARTIFACTS: &str = r##"{"count":3,"value":[
  {"id":7,"name":"drop","source":"3dc8fd7e-4368-5a92-293e-d53cefc8c4c3",
   "resource":{"type":"Container","data":"#/1234/drop",
     "properties":{"localpath":"/home/vsts/work/1/a","artifactsize":"128201"},
     "url":"https://dev.azure.com/fabrikam/6ce954b1-ce1f-45d1-b94d-e6bf2464ba2c/_apis/build/builds/42/artifacts?artifactName=drop&api-version=7.1",
     "downloadUrl":"https://dev.azure.com/fabrikam/6ce954b1-ce1f-45d1-b94d-e6bf2464ba2c/_apis/build/builds/42/artifacts?artifactName=drop&api-version=7.1&%24format=zip"}},
  {"id":8,"name":"coverage report","source":"3dc8fd7e-4368-5a92-293e-d53cefc8c4c4",
   "resource":{"type":"PipelineArtifact","data":"982AD6B26CC4D70B8685AB6D007D98DCF70124FCF9FE7719FAAC72A8117B877701",
     "properties":{"RootId":"982AD6B26CC4D70B8685AB6D007D98DCF70124FCF9FE7719FAAC72A8117B877701","artifactsize":"87441379","HashType":"DEDUPNODEORCHUNK","DomainId":"0"},
     "url":"https://dev.azure.com/fabrikam/6ce954b1-ce1f-45d1-b94d-e6bf2464ba2c/_apis/build/builds/42/artifacts?artifactName=coverage%20report&api-version=7.1",
     "downloadUrl":"https://artprodcus3.artifacts.visualstudio.com/A1b2c3/6ce954b1/_apis/artifact/cGlwZWxpbmVhcnRpZmFjdDovL2ZhYnJpa2Ft0/content?format=zip"}},
  {"id":9,"name":"elsewhere",
   "resource":{"type":"FilePath","data":"\\\\share\\drops\\42",
     "downloadUrl":"https://files.example.com/drops/42.zip"}}
]}"##;

#[test]
fn azure_lists_and_downloads_build_artifacts() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber/_apis/build/builds/42/artifacts?api-version=7.1",
            json(200, AZURE_ARTIFACTS),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/6ce954b1-ce1f-45d1-b94d-e6bf2464ba2c/_apis/build/builds/42/artifacts?artifactName=drop&api-version=7.1&%24format=zip",
            Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/zip".into())],
                body: b"PK\x03\x04drop".to_vec(),
            },
        ),
        (
            Method::Get,
            "https://artprodcus3.artifacts.visualstudio.com/A1b2c3/6ce954b1/_apis/artifact/cGlwZWxpbmVhcnRpZmFjdDovL2ZhYnJpa2Ft0/content?format=zip",
            Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/zip".into())],
                body: b"PK\x03\x04coverage".to_vec(),
            },
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert!(azure.can_list_artifacts());
    let artifacts = block_on(azure.ci_artifacts("t", "fabrikam/Fiber/Fiber", 42)).unwrap();
    let names: Vec<_> = artifacts.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["coverage report", "drop", "elsewhere"]);
    assert_eq!(
        artifacts[1],
        CiArtifact {
            id: "7".into(),
            name: "drop".into(),
            size: Some(128_201),
            expired: false,
            expires_at: None,
            file_name: "drop.zip".into(),
            download_url: Some("https://dev.azure.com/fabrikam/6ce954b1-ce1f-45d1-b94d-e6bf2464ba2c/_apis/build/builds/42/artifacts?artifactName=drop&api-version=7.1&%24format=zip".into()),
        }
    );
    assert_eq!(artifacts[0].size, Some(87_441_379));
    assert_eq!(artifacts[0].file_name, "coverage report.zip");
    assert_eq!(artifacts[2].size, None);

    let dir = scratch("azure");
    let dest = dir.join("drop.zip");
    block_on(azure.download_ci_artifact("t", "fabrikam/Fiber/Fiber", &artifacts[1], &dest))
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"PK\x03\x04drop");
    let dest = dir.join("coverage.zip");
    block_on(azure.download_ci_artifact("t", "fabrikam/Fiber/Fiber", &artifacts[0], &dest))
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"PK\x03\x04coverage");
    // A link off Azure DevOps never gets the token.
    let dest = dir.join("elsewhere.zip");
    let error =
        block_on(azure.download_ci_artifact("t", "fabrikam/Fiber/Fiber", &artifacts[2], &dest))
            .unwrap_err();
    assert!(error.to_string().contains("files.example.com"), "{error}");
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(&dir);
    let requests = client.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].header_value("Authorization"),
        Some("Basic OnQ=")
    );
    assert!(client.finished());
}

#[test]
fn azure_server_sends_its_token_only_to_itself() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://tfs.example.com/tfs/DefaultCollection/Fiber/_apis/build/builds/42/artifacts?api-version=7.1",
            json(
                200,
                r#"{"count":2,"value":[
  {"id":1,"name":"drop","resource":{"type":"Container",
    "downloadUrl":"https://tfs.example.com/tfs/DefaultCollection/Fiber/_apis/build/builds/42/artifacts?artifactName=drop&%24format=zip"}},
  {"id":2,"name":"cloud","resource":{"type":"PipelineArtifact",
    "downloadUrl":"https://artprodcus3.artifacts.visualstudio.com/x/content?format=zip"}}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://tfs.example.com/tfs/DefaultCollection/Fiber/_apis/build/builds/42/artifacts?artifactName=drop&%24format=zip",
            Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/zip".into())],
                body: b"PK".to_vec(),
            },
        ),
    ]);
    let azure = AzureDevOps::new(&client, "https://tfs.example.com/tfs/DefaultCollection");
    let artifacts = block_on(azure.ci_artifacts("t", "DefaultCollection/Fiber/Fiber", 42)).unwrap();
    let dir = scratch("azure-server");
    let drop = artifacts.iter().find(|a| a.name == "drop").unwrap();
    block_on(azure.download_ci_artifact(
        "t",
        "DefaultCollection/Fiber/Fiber",
        drop,
        &dir.join("d.zip"),
    ))
    .unwrap();
    let cloud = artifacts.iter().find(|a| a.name == "cloud").unwrap();
    assert!(
        block_on(azure.download_ci_artifact(
            "t",
            "DefaultCollection/Fiber/Fiber",
            cloud,
            &dir.join("c.zip")
        ))
        .is_err()
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(client.finished());
}

/// `GET /repos/{owner}/{repo}/actions/runs/{run}/artifacts`, as Gitea 1.24
/// and Forgejo 16 send it.
const GITEA_ARTIFACTS: &str = r#"{"total_count":2,"artifacts":[
  {"id":31,"name":"test-results","size_in_bytes":2048,
   "url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/artifacts/31",
   "archive_download_url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/artifacts/31/zip",
   "expired":false,"workflow_run":{"id":7,"repository_id":3,"head_sha":"def456"},
   "created_at":"2026-12-01T09:05:00Z","updated_at":"2026-12-01T09:05:00Z","expires_at":"2027-03-01T09:05:00Z"},
  {"id":30,"name":"binaries","size_in_bytes":10485760,
   "url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/artifacts/30",
   "archive_download_url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/artifacts/30/zip",
   "expired":true,"workflow_run":{"id":7,"repository_id":3,"head_sha":"def456"},
   "created_at":"2026-08-01T09:05:00Z","updated_at":"2026-08-01T09:05:00Z","expires_at":"0001-01-01T00:00:00Z"}
]}"#;

#[test]
fn gitea_lists_and_downloads_run_artifacts() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/7/artifacts?limit=50",
            json(200, GITEA_ARTIFACTS),
        ),
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/artifacts/31/zip",
            Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/zip".into())],
                body: b"PK\x03\x04tests".to_vec(),
            },
        ),
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/artifacts/30/zip",
            json(
                404,
                r#"{"message":"Artifact has expired","url":"https://gitea.example.com/api/swagger"}"#,
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    assert!(gitea.can_list_artifacts());
    let artifacts = block_on(gitea.ci_artifacts("t", "ada/engine", 7)).unwrap();
    assert_eq!(
        artifacts,
        [
            CiArtifact {
                id: "31".into(),
                name: "test-results".into(),
                size: Some(2048),
                expired: false,
                expires_at: Some("2027-03-01T09:05:00Z".into()),
                file_name: "test-results.zip".into(),
                download_url: None,
            },
            CiArtifact {
                id: "30".into(),
                name: "binaries".into(),
                size: Some(10_485_760),
                expired: true,
                expires_at: None,
                file_name: "binaries.zip".into(),
                download_url: None,
            },
        ]
    );
    let dir = scratch("gitea");
    let dest = dir.join("tests.zip");
    block_on(gitea.download_ci_artifact("t", "ada/engine", &artifacts[0], &dest)).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"PK\x03\x04tests");
    let gone = dir.join("binaries.zip");
    let error =
        block_on(gitea.download_ci_artifact("t", "ada/engine", &artifacts[1], &gone)).unwrap_err();
    assert!(error.to_string().contains("expired"), "{error}");
    assert!(!gone.exists());
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        client.requests()[1].header_value("Authorization"),
        Some("token t")
    );
    assert!(client.finished());
}

/// Before Gitea 1.24 and Forgejo 16 there is no artifacts API.
#[test]
fn older_gitea_says_it_cant_list_artifacts() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs/7/artifacts?limit=50",
            json(
                404,
                r#"{"errors":null,"message":"not found","url":"https://codeberg.org/api/swagger"}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs/8/artifacts?limit=50",
            json(200, r#"{"total_count":0,"artifacts":null}"#),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let error = block_on(gitea.ci_artifacts("t", "ada/engine", 7)).unwrap_err();
    assert!(
        error.to_string().contains("Newer Gitea and Forgejo"),
        "{error}"
    );
    assert_eq!(
        block_on(gitea.ci_artifacts("t", "ada/engine", 8)).unwrap(),
        []
    );
    assert!(client.finished());
}
