//! Starting CI by hand on a branch, against responses shaped like the
//! documented ones.

mod recorded;

use bonsai_providers::{Bitbucket, GitHub, GitLab, Gitea, Method, Provider, Response};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn empty(status: u16) -> Response {
    Response {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

fn last_body(client: &Recorded) -> serde_json::Value {
    let seen = client.seen.lock().unwrap();
    serde_json::from_slice(&seen.last().unwrap().body).unwrap()
}

#[test]
fn github_lists_active_workflows_and_dispatches_one() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/workflows?per_page=100",
            json(
                200,
                r#"{"total_count":3,"workflows":[
  {"id":11,"name":"CI","path":".github/workflows/ci.yml","state":"active"},
  {"id":12,"name":"Old","path":".github/workflows/old.yml","state":"disabled_manually"},
  {"id":13,"name":"Release","path":".github/workflows/release.yml","state":"active"}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/actions/workflows/13/dispatches",
            empty(204),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_start_runs());
    let workflows = block_on(github.workflows("t", "ada/engine")).unwrap();
    let names: Vec<_> = workflows.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["CI", "Release"]);
    assert_eq!(workflows[1].path, ".github/workflows/release.yml");
    block_on(github.start_run("t", "ada/engine", &workflows[1].id, "main")).unwrap();
    assert_eq!(last_body(&client), serde_json::json!({ "ref": "main" }));
}

#[test]
fn gitlab_starts_a_pipeline_on_a_branch() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/pipeline",
        json(201, r#"{"id":5,"status":"created"}"#),
    )]);
    let gitlab = GitLab::new(&client);
    let workflows = block_on(gitlab.workflows("t", "ada/engine")).unwrap();
    assert_eq!(workflows.len(), 1);
    block_on(gitlab.start_run("t", "ada/engine", &workflows[0].id, "feature/x")).unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({ "ref": "feature/x" })
    );
}

#[test]
fn bitbucket_starts_a_pipeline_on_a_branch() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/",
        json(201, r#"{"uuid":"{1}","build_number":9}"#),
    )]);
    let bitbucket = Bitbucket::new(&client);
    block_on(bitbucket.start_run("t", "ada/engine", "pipeline", "main")).unwrap();
    assert_eq!(
        last_body(&client)["target"]["ref_name"],
        serde_json::json!("main")
    );
}

#[test]
fn gitea_lists_active_workflows_and_dispatches_one() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/workflows",
            json(
                200,
                r#"{"total_count":2,"workflows":[
  {"id":"ci.yml","name":"ci.yml","path":".gitea/workflows/ci.yml","state":"active",
   "created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-01T09:00:00Z",
   "url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/workflows/ci.yml",
   "html_url":"https://gitea.example.com/ada/engine/src/branch/main/.gitea/workflows/ci.yml",
   "badge_url":"https://gitea.example.com/ada/engine/actions/workflows/ci.yml/badge.svg?branch=main"},
  {"id":"old.yml","name":"old.yml","path":".gitea/workflows/old.yml","state":"disabled_manually"}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/workflows/ci.yml/dispatches",
            empty(204),
        ),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    assert!(gitea.can_start_runs());
    let workflows = block_on(gitea.workflows("t", "ada/engine")).unwrap();
    assert_eq!(workflows.len(), 1);
    assert_eq!(workflows[0].id, "ci.yml");
    assert_eq!(workflows[0].path, ".gitea/workflows/ci.yml");
    block_on(gitea.start_run("t", "ada/engine", &workflows[0].id, "feature/x")).unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({ "ref": "feature/x" })
    );
}

#[test]
fn forgejo_offers_the_workflow_files_it_reads() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/workflows",
            json(404, r#"{"message":"404 page not found"}"#),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/contents/.forgejo/workflows",
            json(
                404,
                r#"{"message":"object does not exist [id: , rel_path: .forgejo]"}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/contents/.gitea/workflows",
            json(
                200,
                r#"[
  {"name":"README.md","path":".gitea/workflows/README.md","sha":"a1","type":"file","size":10},
  {"name":"release.yaml","path":".gitea/workflows/release.yaml","sha":"a2","type":"file","size":400},
  {"name":"shared","path":".gitea/workflows/shared","sha":"a3","type":"dir","size":0},
  {"name":"test.yml","path":".gitea/workflows/test.yml","sha":"a4","type":"file","size":300}]"#,
            ),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/workflows/test.yml/dispatches",
            json(404, r#"{"message":"workflow not found"}"#),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let workflows = block_on(gitea.workflows("t", "ada/engine")).unwrap();
    let names: Vec<_> = workflows.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(names, ["release.yaml", "test.yml"]);
    assert_eq!(workflows[1].path, ".gitea/workflows/test.yml");
    let error = block_on(gitea.start_run("t", "ada/engine", "test.yml", "main")).unwrap_err();
    assert!(
        error.to_string().contains("couldn't find test.yml"),
        "{error}"
    );
}
