//! Starting CI by hand on a branch, against responses shaped like the
//! documented ones.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, CheckState, GitHub, GitLab, Gitea, InputValue, Method, Provider,
    Response, RunInputs,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn empty(status: u16) -> Response {
    Response {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

fn none() -> RunInputs {
    RunInputs::default()
}

fn deploy_inputs() -> RunInputs {
    RunInputs {
        inputs: vec![
            ("environment".into(), InputValue::Text("staging".into())),
            ("dry_run".into(), InputValue::Bool(false)),
            ("replicas".into(), InputValue::Number("3".into())),
        ],
        variables: Vec::new(),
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
    block_on(github.start_run("t", "ada/engine", &workflows[1].id, "main", &none())).unwrap();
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
    block_on(gitlab.start_run("t", "ada/engine", &workflows[0].id, "feature/x", &none())).unwrap();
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
    block_on(bitbucket.start_run("t", "ada/engine", "pipeline", "main", &none())).unwrap();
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
    block_on(gitea.start_run("t", "ada/engine", &workflows[0].id, "feature/x", &none())).unwrap();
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
    let error =
        block_on(gitea.start_run("t", "ada/engine", "test.yml", "main", &none())).unwrap_err();
    assert!(
        error.to_string().contains("couldn't find test.yml"),
        "{error}"
    );
}

#[test]
fn github_sends_inputs_as_strings_and_caps_them() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.github.com/repos/ada/engine/actions/workflows/13/dispatches",
        json(
            200,
            r#"{"workflow_run_id":7,"run_url":"https://api.github.com/repos/ada/engine/actions/runs/7","html_url":"https://github.com/ada/engine/actions/runs/7"}"#,
        ),
    )]);
    let github = GitHub::new(&client);
    assert!(!github.can_set_run_variables());
    assert!(!github.can_play_jobs());
    block_on(github.start_run("t", "ada/engine", "13", "main", &deploy_inputs())).unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({
            "ref": "main",
            "inputs": { "environment": "staging", "dry_run": "false", "replicas": "3" }
        })
    );
    let many = RunInputs {
        inputs: (0..26)
            .map(|i| (format!("i{i}"), InputValue::Text(String::new())))
            .collect(),
        variables: Vec::new(),
    };
    let error = block_on(github.start_run("t", "ada/engine", "13", "main", &many)).unwrap_err();
    assert!(error.to_string().contains("at most 25"), "{error}");
}

#[test]
fn gitea_sends_inputs_as_strings() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://gitea.example.com/api/v1/repos/ada/engine/actions/workflows/deploy.yml/dispatches",
        empty(204),
    )]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    block_on(gitea.start_run("t", "ada/engine", "deploy.yml", "main", &deploy_inputs())).unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({
            "ref": "main",
            "inputs": { "environment": "staging", "dry_run": "false", "replicas": "3" }
        })
    );
}

#[test]
fn gitlab_sends_typed_inputs_and_variables() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/pipeline",
        json(201, r#"{"id":6,"status":"created"}"#),
    )]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_set_run_variables());
    let mut inputs = deploy_inputs();
    inputs.variables = vec![("DEPLOY_NOTE".into(), "hello world".into())];
    block_on(gitlab.start_run("t", "ada/engine", "pipeline", "main", &inputs)).unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({
            "ref": "main",
            "inputs": { "environment": "staging", "dry_run": false, "replicas": 3 },
            "variables": [{ "key": "DEPLOY_NOTE", "value": "hello world" }]
        })
    );
}

#[test]
fn bitbucket_starts_a_custom_pipeline_with_its_variables() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/",
        json(201, r#"{"uuid":"{2}","build_number":10}"#),
    )]);
    let bitbucket = Bitbucket::new(&client);
    let inputs = RunInputs {
        inputs: vec![("Environment".into(), InputValue::Text("dev".into()))],
        variables: Vec::new(),
    };
    block_on(bitbucket.start_run("t", "ada/engine", "custom:deploy", "main", &inputs)).unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({
            "target": {
                "type": "pipeline_ref_target",
                "ref_type": "branch",
                "ref_name": "main",
                "selector": { "type": "custom", "pattern": "deploy" }
            },
            "variables": [{ "key": "Environment", "value": "dev" }]
        })
    );
}

#[test]
fn azure_devops_queues_with_template_parameters() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://dev.azure.com/fabrikam/Fiber/_apis/build/builds?api-version=7.1",
        json(200, r#"{"id":77,"status":"notStarted"}"#),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    block_on(azure.start_run(
        "pat",
        "fabrikam/Fiber/engine",
        "5",
        "main",
        &deploy_inputs(),
    ))
    .unwrap();
    assert_eq!(
        last_body(&client),
        serde_json::json!({
            "definition": { "id": 5 },
            "sourceBranch": "refs/heads/main",
            "templateParameters": { "environment": "staging", "dry_run": "false", "replicas": "3" }
        })
    );
}

#[test]
fn gitlab_shows_manual_jobs_and_plays_one() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/pipelines/500/jobs?per_page=100",
            json(
                200,
                r#"[{"id":9,"name":"build","status":"success","web_url":"https://gitlab.com/ada/engine/-/jobs/9"},
  {"id":10,"name":"deploy","status":"manual","web_url":"https://gitlab.com/ada/engine/-/jobs/10"},
  {"id":11,"name":"lint","status":"skipped","web_url":"https://gitlab.com/ada/engine/-/jobs/11"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/jobs/10/play",
            json(200, r#"{"id":10,"name":"deploy","status":"pending"}"#),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_play_jobs());
    let jobs = block_on(gitlab.ci_run_jobs("t", "ada/engine", 500)).unwrap();
    let states: Vec<_> = jobs.iter().map(|j| j.state).collect();
    assert_eq!(
        states,
        [CheckState::Success, CheckState::Manual, CheckState::Skipped]
    );
    block_on(gitlab.play_ci_job("t", "ada/engine", jobs[1].job.as_deref().unwrap())).unwrap();
    let seen = client.seen.lock().unwrap();
    assert_eq!(
        seen.last().unwrap().url,
        "https://gitlab.com/api/v4/projects/ada%2Fengine/jobs/10/play"
    );
}

#[test]
fn other_hosts_cant_play_jobs() {
    let client = Recorded::new(Vec::new());
    assert!(!Bitbucket::new(&client).can_play_jobs());
    assert!(!Gitea::new(&client, "gitea.example.com").can_play_jobs());
    assert!(!AzureDevOps::new(&client, "dev.azure.com").can_play_jobs());
    let error = block_on(GitHub::new(&client).play_ci_job("t", "ada/engine", "1")).unwrap_err();
    assert!(
        error.to_string().contains("can't be started by hand"),
        "{error}"
    );
}
