//! CI runs on GitHub Actions, GitLab pipelines and Bitbucket Pipelines, against responses shaped
//! like their documented ones.

mod recorded;

use bonsai_providers::{Bitbucket, CheckState, GitHub, GitLab, Gitea, Method, Provider};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json};

#[test]
fn github_lists_reruns_and_cancels_workflow_runs() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs?per_page=30&branch=feature%2Fsync",
            json(
                200,
                r#"{"total_count":2,"workflow_runs":[
  {"id":11,"name":"CI","display_title":"Add the sync bar","head_branch":"feature/sync","head_sha":"abc123",
   "event":"push","status":"in_progress","conclusion":null,"created_at":"2026-12-02T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/11","actor":{"login":"grace"}},
  {"id":10,"name":"CI","display_title":"Fix the build","head_branch":"feature/sync","head_sha":"def456",
   "event":"pull_request","status":"completed","conclusion":"failure","created_at":"2026-12-01T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/10","actor":null}
]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs/10/jobs?per_page=100",
            json(
                200,
                r#"{"total_count":2,"jobs":[
  {"id":1,"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/actions/runs/10/job/1"},
  {"id":2,"name":"macos","status":"completed","conclusion":"failure","html_url":null}
]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/jobs/2/logs",
            json(200, "2026-12-01T09:00:01.0000000Z ##[error]test failed\n"),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/actions/runs/10/rerun-failed-jobs",
            json(201, "{}"),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/actions/runs/10/rerun",
            json(201, "{}"),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/actions/runs/11/cancel",
            json(202, "{}"),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_list_runs());
    let runs = block_on(github.ci_runs("t", "ada/engine", Some("feature/sync"))).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].title, "Add the sync bar");
    assert_eq!(runs[0].state, CheckState::Pending);
    assert_eq!(runs[0].actor.as_deref(), Some("grace"));
    assert_eq!(runs[1].state, CheckState::Failure);
    assert_eq!(runs[1].event, "pull_request");
    let jobs = block_on(github.ci_run_jobs("t", "ada/engine", 10)).unwrap();
    assert_eq!(
        jobs.iter().map(|job| job.state).collect::<Vec<_>>(),
        [CheckState::Success, CheckState::Failure]
    );
    assert_eq!(jobs[1].job.as_deref(), Some("2"));
    let log = block_on(github.ci_job_log("t", "ada/engine", 10, "2")).unwrap();
    assert!(log.contains("##[error]test failed"), "{log}");
    block_on(github.rerun_ci_run("t", "ada/engine", 10, true)).unwrap();
    block_on(github.rerun_ci_run("t", "ada/engine", 10, false)).unwrap();
    block_on(github.cancel_ci_run("t", "ada/engine", 11)).unwrap();
    assert!(client.finished());
}

#[test]
fn gitlab_lists_retries_and_cancels_pipelines() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines?per_page=30",
            json(
                200,
                r#"[{"id":501,"iid":42,"status":"running","ref":"main","sha":"abc123","source":"push",
   "created_at":"2026-12-02T09:00:00.000Z","web_url":"https://gitlab.com/team/engine/-/pipelines/501"},
  {"id":500,"iid":41,"status":"canceled","ref":"main","sha":"def456","source":"web","name":"Nightly",
   "created_at":"2026-12-01T09:00:00.000Z","web_url":"https://gitlab.com/team/engine/-/pipelines/500",
   "user":{"username":"ada"}}]"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/500/jobs?per_page=100",
            json(
                200,
                r#"[{"id":9,"name":"test","status":"canceled","web_url":"https://gitlab.com/team/engine/-/jobs/9"}]"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/jobs/9/trace",
            json(200, "$ cargo test\nerror: 1 test failed\n"),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/500/retry",
            json(201, "{}"),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/v4/projects/team%2Fengine/pipelines/501/cancel",
            json(200, "{}"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let runs = block_on(gitlab.ci_runs("t", "team/engine", None)).unwrap();
    assert_eq!(runs[0].title, "Pipeline #42");
    assert_eq!(runs[0].name, "Pipeline");
    assert_eq!(runs[0].state, CheckState::Pending);
    assert_eq!(runs[1].name, "Nightly");
    assert_eq!(runs[1].state, CheckState::Skipped);
    assert_eq!(runs[1].actor.as_deref(), Some("ada"));
    let jobs = block_on(gitlab.ci_run_jobs("t", "team/engine", 500)).unwrap();
    assert_eq!(jobs[0].name, "test");
    let log = block_on(gitlab.ci_job_log("t", "team/engine", 500, "9")).unwrap();
    assert_eq!(log, "$ cargo test\nerror: 1 test failed\n");
    block_on(gitlab.rerun_ci_run("t", "team/engine", 500, false)).unwrap();
    block_on(gitlab.cancel_ci_run("t", "team/engine", 501)).unwrap();
    assert!(client.finished());
}

#[test]
fn other_providers_say_runs_are_not_available() {
    let gitea = Gitea::new(Offline, "https://codeberg.org");
    assert!(!gitea.can_list_runs());
    let error = block_on(gitea.ci_runs("t", "ada/engine", None)).unwrap_err();
    assert!(error.to_string().contains("can't be listed"), "{error}");
}

const PIPELINES: &str = r#"{"pagelen":30,"values":[
  {"uuid":"{p-2}","build_number":42,"created_on":"2026-12-02T09:00:00Z",
   "creator":{"display_name":"Ada Lovelace","nickname":"ada"},
   "target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"main",
     "commit":{"type":"commit","hash":"abc123"},"selector":{"type":"default"}},
   "trigger":{"name":"PUSH"},"state":{"name":"IN_PROGRESS","stage":{"name":"RUNNING"}}},
  {"uuid":"{p-1}","build_number":41,"created_on":"2026-12-01T09:00:00Z",
   "target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"main",
     "commit":{"type":"commit","hash":"def456"},"selector":{"type":"custom","pattern":"deploy"}},
   "trigger":{"name":"MANUAL"},"state":{"name":"COMPLETED","result":{"name":"FAILED"}}}
]}"#;

#[test]
fn bitbucket_lists_reruns_and_stops_pipelines() {
    let all = "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/?sort=-created_on&pagelen=100";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/?sort=-created_on&pagelen=30&target.ref_name=main",
            json(200, PIPELINES),
        ),
        (Method::Get, all, json(200, PIPELINES)),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/%7Bp-1%7D/steps/?pagelen=100",
            json(
                200,
                r#"{"values":[
  {"uuid":"{s-1}","name":"Build","state":{"name":"COMPLETED","result":{"name":"SUCCESSFUL"}}},
  {"uuid":"{s-2}","name":"Deploy","state":{"name":"COMPLETED","result":{"name":"FAILED"}}}
]}"#,
            ),
        ),
        (Method::Get, all, json(200, PIPELINES)),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/%7Bp-1%7D/steps/%7Bs-2%7D/log",
            json(200, "+ ./deploy.sh\nPermission denied\n"),
        ),
        (Method::Get, all, json(200, PIPELINES)),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/",
            json(201, r#"{"uuid":"{p-3}","build_number":43}"#),
        ),
        (Method::Get, all, json(200, PIPELINES)),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/ada/engine/pipelines/%7Bp-2%7D/stopPipeline",
            json(204, ""),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_list_runs());
    let runs = block_on(bitbucket.ci_runs("t", "ada/engine", Some("main"))).unwrap();
    let rows: Vec<(u64, &str, &str, &str, CheckState, &str)> = runs
        .iter()
        .map(|r| {
            (
                r.id,
                r.name.as_str(),
                r.branch.as_str(),
                r.sha.as_str(),
                r.state,
                r.event.as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                42,
                "Pipeline",
                "main",
                "abc123",
                CheckState::Pending,
                "push"
            ),
            (
                41,
                "Pipeline: deploy",
                "main",
                "def456",
                CheckState::Failure,
                "manual"
            ),
        ]
    );
    assert_eq!(runs[0].actor.as_deref(), Some("ada"));
    assert_eq!(
        runs[0].url,
        "https://bitbucket.org/ada/engine/pipelines/results/42"
    );

    let steps = block_on(bitbucket.ci_run_jobs("t", "ada/engine", 41)).unwrap();
    let states: Vec<(&str, CheckState)> =
        steps.iter().map(|s| (s.name.as_str(), s.state)).collect();
    assert_eq!(
        states,
        [
            ("Build", CheckState::Success),
            ("Deploy", CheckState::Failure)
        ]
    );

    assert_eq!(steps[1].job.as_deref(), Some("{s-2}"));
    let log = block_on(bitbucket.ci_job_log("t", "ada/engine", 41, "{s-2}")).unwrap();
    assert!(log.contains("Permission denied"), "{log}");

    block_on(bitbucket.rerun_ci_run("t", "ada/engine", 41, true)).unwrap();
    let rerun: serde_json::Value = serde_json::from_slice(&client.requests()[6].body).unwrap();
    assert_eq!(rerun["target"]["commit"]["hash"], "def456");
    assert_eq!(rerun["target"]["selector"]["pattern"], "deploy");

    block_on(bitbucket.cancel_ci_run("t", "ada/engine", 42)).unwrap();
    assert!(client.finished());
}
