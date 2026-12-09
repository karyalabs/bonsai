//! CI run artifacts and annotations on GitHub Actions and GitLab pipelines,
//! against responses shaped like their documented ones.

mod recorded;

use bonsai_providers::{
    AnnotationLevel, Bitbucket, CiArtifact, GitHub, GitLab, Method, Provider, Response,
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
            },
            CiArtifact {
                id: "13".into(),
                name: "coverage".into(),
                size: Some(1_048_576),
                expired: true,
                expires_at: Some("2026-11-01T09:05:00Z".into()),
                file_name: "coverage.zip".into(),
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
