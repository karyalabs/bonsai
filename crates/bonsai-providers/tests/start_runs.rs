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
fn gitea_cannot_start_runs() {
    let client = Recorded::new(vec![]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(!gitea.can_start_runs());
    assert!(block_on(gitea.start_run("t", "ada/engine", "1", "main")).is_err());
}
