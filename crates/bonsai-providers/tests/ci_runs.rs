//! CI runs on GitHub Actions, GitLab pipelines, Bitbucket Pipelines and Gitea and Forgejo
//! Actions, against responses shaped like their documented ones.

mod recorded;

use bonsai_providers::{Bitbucket, CheckState, GitHub, GitLab, Gitea, Method, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json};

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
                // Newest first, as GitLab lists them.
                r#"[{"id":9,"name":"test","status":"canceled","web_url":"https://gitlab.com/team/engine/-/jobs/9"},
                    {"id":8,"name":"build","status":"success","web_url":"https://gitlab.com/team/engine/-/jobs/8"}]"#,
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
    // In the order they ran.
    assert_eq!(
        jobs.iter().map(|job| job.name.as_str()).collect::<Vec<_>>(),
        ["build", "test"]
    );
    let log = block_on(gitlab.ci_job_log("t", "team/engine", 500, "9")).unwrap();
    assert_eq!(log, "$ cargo test\nerror: 1 test failed\n");
    block_on(gitlab.rerun_ci_run("t", "team/engine", 500, false)).unwrap();
    block_on(gitlab.cancel_ci_run("t", "team/engine", 501)).unwrap();
    assert!(client.finished());
}

#[test]
fn gitea_lists_reruns_and_cancels_action_runs() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs?limit=30&branch=feature%2Fsync&ref=refs%2Fheads%2Ffeature%2Fsync",
            json(
                200,
                r#"{"total_count":2,"workflow_runs":[
  {"id":42,"url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/42",
   "html_url":"https://gitea.example.com/ada/engine/actions/runs/7","display_title":"Add the sync bar",
   "path":"ci.yml@refs/heads/feature/sync","event":"push","run_attempt":1,"run_number":7,
   "head_sha":"abc123","head_branch":"feature/sync","status":"in_progress","conclusion":"",
   "actor":{"id":2,"login":"grace","full_name":"Grace Hopper"},
   "trigger_actor":{"id":2,"login":"grace","full_name":"Grace Hopper"},
   "started_at":"2026-12-02T09:00:00Z","completed_at":"1970-01-01T00:00:00Z"},
  {"id":41,"url":"https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/41",
   "html_url":"https://gitea.example.com/ada/engine/actions/runs/6","display_title":"Fix the build",
   "path":"lint.yaml@refs/heads/feature/sync","event":"pull_request","run_attempt":1,"run_number":6,
   "head_sha":"def456","head_branch":"feature/sync","status":"completed","conclusion":"failure",
   "started_at":"2026-12-01T09:00:00Z","completed_at":"2026-12-01T09:03:00Z"}
]}"#,
            ),
        ),
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/41/jobs?limit=50",
            json(
                200,
                r#"{"total_count":2,"jobs":[
  {"id":101,"run_id":41,"name":"core","status":"completed","conclusion":"success",
   "html_url":"https://gitea.example.com/ada/engine/actions/runs/6/jobs/0","labels":["ubuntu-latest"]},
  {"id":102,"run_id":41,"name":"clippy","status":"completed","conclusion":"failure",
   "html_url":"https://gitea.example.com/ada/engine/actions/runs/6/jobs/1","labels":["ubuntu-latest"]}
]}"#,
            ),
        ),
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/jobs/102/logs",
            json(
                200,
                "2026-12-01T09:00:01.0000000Z error: this function has too many arguments\n",
            ),
        ),
        (
            Method::Post,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/41/rerun-failed-jobs",
            json(201, "{}"),
        ),
        (
            Method::Post,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/41/rerun",
            json(201, "{}"),
        ),
        (
            Method::Post,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/42/cancel",
            json(200, "{}"),
        ),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    assert!(gitea.can_list_runs());
    let runs = block_on(gitea.ci_runs("t", "ada/engine", Some("feature/sync"))).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].id, 42);
    assert_eq!(runs[0].name, "ci.yml");
    assert_eq!(runs[0].title, "Add the sync bar");
    assert_eq!(runs[0].state, CheckState::Pending);
    assert_eq!(runs[0].actor.as_deref(), Some("grace"));
    assert_eq!(runs[0].created_at, "2026-12-02T09:00:00Z");
    assert_eq!(
        runs[0].url,
        "https://gitea.example.com/ada/engine/actions/runs/7"
    );
    assert_eq!(runs[1].name, "lint.yaml");
    assert_eq!(runs[1].state, CheckState::Failure);
    assert_eq!(runs[1].event, "pull_request");
    assert_eq!(runs[1].actor, None);
    let jobs = block_on(gitea.ci_run_jobs("t", "ada/engine", 41)).unwrap();
    assert_eq!(
        jobs.iter().map(|job| job.state).collect::<Vec<_>>(),
        [CheckState::Success, CheckState::Failure]
    );
    assert_eq!(jobs[1].job.as_deref(), Some("102"));
    let log = block_on(gitea.ci_job_log("t", "ada/engine", 41, "102")).unwrap();
    assert!(log.contains("too many arguments"), "{log}");
    block_on(gitea.rerun_ci_run("t", "ada/engine", 41, true)).unwrap();
    block_on(gitea.rerun_ci_run("t", "ada/engine", 41, false)).unwrap();
    block_on(gitea.cancel_ci_run("t", "ada/engine", 42)).unwrap();
    assert!(client.finished());
}

#[test]
fn forgejo_lists_runs_and_reruns_failed_jobs_one_by_one() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs?limit=30&branch=main&ref=refs%2Fheads%2Fmain",
            json(
                200,
                r#"{"workflow_runs":[
  {"id":9101,"title":"Fix the build","repository_id":77,"owner_id":5,"workflow_id":"test.yml",
   "index_in_repo":15,"trigger_user":{"id":5,"login":"ada","full_name":"Ada Lovelace"},
   "ScheduleID":0,"prettyref":"main","is_ref_deleted":false,"commit_sha":"def456",
   "is_fork_pull_request":false,"need_approval":false,"approved_by":0,"event":"push",
   "event_payload":"{}","trigger_event":"push","status":"failure",
   "started":"2026-12-01T09:00:05Z","stopped":"2026-12-01T09:02:00Z",
   "created":"2026-12-01T09:00:00Z","updated":"2026-12-01T09:02:00Z","duration":115000000000,
   "html_url":"https://codeberg.org/ada/engine/actions/runs/15"},
  {"id":9099,"title":"Older work","workflow_id":"test.yml","index_in_repo":14,
   "prettyref":"feature/old","commit_sha":"aaa111","event":"push","status":"success",
   "created":"2026-11-30T09:00:00Z","html_url":"https://codeberg.org/ada/engine/actions/runs/14"}
],"total_count":2}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs/9101/jobs?limit=50",
            json(
                200,
                r#"[
  {"id":501,"run_id":9101,"task_id":7001,"attempt":1,"handle":"h1","name":"build","owner_id":5,
   "repo_id":77,"runs_on":["docker"],"needs":null,"status":"failure",
   "html_url":"https://codeberg.org/ada/engine/actions/runs/15/jobs/0"},
  {"id":502,"run_id":9101,"task_id":0,"attempt":0,"handle":"h2","name":"deploy","owner_id":5,
   "repo_id":77,"runs_on":["docker"],"needs":["build"],"status":"skipped",
   "html_url":"https://codeberg.org/ada/engine/actions/runs/15/jobs/1"}
]"#,
            ),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs/9101/rerun-failed-jobs",
            json(404, r#"{"message":"The target couldn't be found."}"#),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs/9101/jobs?limit=50",
            json(
                200,
                r#"[{"id":501,"name":"build","status":"failure"},{"id":502,"name":"deploy","status":"skipped"},
  {"id":503,"name":"build (arm)","status":"cancelled"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/jobs/501/rerun",
            json(204, ""),
        ),
        // A cancelled job, such as a failed one's matrix sibling, runs again
        // too.
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/jobs/503/rerun",
            json(204, ""),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/actions/runs/9101/rerun",
            json(204, ""),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let runs = block_on(gitea.ci_runs("t", "ada/engine", Some("main"))).unwrap();
    // Forgejo before 15 ignores `ref`: the other branch's run is left out.
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, 9101);
    assert_eq!(runs[0].name, "test.yml");
    assert_eq!(runs[0].title, "Fix the build");
    assert_eq!(runs[0].branch, "main");
    assert_eq!(runs[0].sha, "def456");
    assert_eq!(runs[0].state, CheckState::Failure);
    assert_eq!(runs[0].created_at, "2026-12-01T09:00:00Z");
    assert_eq!(runs[0].actor.as_deref(), Some("ada"));
    let jobs = block_on(gitea.ci_run_jobs("t", "ada/engine", 9101)).unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].state, CheckState::Failure);
    assert_eq!(jobs[0].job.as_deref(), Some("501"));
    assert_eq!(jobs[1].state, CheckState::Skipped);
    block_on(gitea.rerun_ci_run("t", "ada/engine", 9101, true)).unwrap();
    block_on(gitea.rerun_ci_run("t", "ada/engine", 9101, false)).unwrap();
    assert!(client.finished());
}

#[test]
fn older_gitea_and_forgejo_build_runs_from_their_tasks() {
    let tasks = r#"{"workflow_runs":[
  {"id":303,"name":"test","head_branch":"main","head_sha":"abc123","run_number":8,"event":"push",
   "display_title":"Bump the version","status":"running","workflow_id":"ci.yml",
   "url":"https://git.example.com/ada/engine/actions/runs/8/jobs/1",
   "created_at":"2026-12-02T09:00:10Z","updated_at":"2026-12-02T09:01:00Z",
   "run_started_at":"2026-12-02T09:00:10Z"},
  {"id":302,"name":"lint","head_branch":"main","head_sha":"abc123","run_number":8,"event":"push",
   "display_title":"Bump the version","status":"success","workflow_id":"ci.yml",
   "url":"https://git.example.com/ada/engine/actions/runs/8/jobs/0",
   "created_at":"2026-12-02T09:00:00Z","updated_at":"2026-12-02T09:00:40Z",
   "run_started_at":"2026-12-02T09:00:00Z"},
  {"id":301,"name":"test","head_branch":"main","head_sha":"def456","run_number":7,"event":"push",
   "display_title":"Fix the build","status":"failure","workflow_id":"ci.yml",
   "url":"https://git.example.com/ada/engine/actions/runs/7/jobs/0",
   "created_at":"2026-12-01T09:00:00Z","updated_at":"2026-12-01T09:02:00Z",
   "run_started_at":"2026-12-01T09:00:00Z"}
],"total_count":3}"#;
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://git.example.com/api/v1/repos/ada/engine/actions/runs?limit=30",
            json(404, r#"{"message":"404 page not found"}"#),
        ),
        (
            Method::Get,
            "https://git.example.com/api/v1/repos/ada/engine/actions/tasks?limit=50",
            json(200, tasks),
        ),
        (
            Method::Get,
            "https://git.example.com/api/v1/repos/ada/engine/actions/runs/8/jobs?limit=50",
            json(404, ""),
        ),
        (
            Method::Get,
            "https://git.example.com/api/v1/repos/ada/engine/actions/runs/8",
            json(404, ""),
        ),
        (
            Method::Get,
            "https://git.example.com/api/v1/repos/ada/engine/actions/tasks?limit=50",
            json(200, tasks),
        ),
        (
            Method::Post,
            "https://git.example.com/api/v1/repos/ada/engine/actions/runs/8/cancel",
            json(404, ""),
        ),
    ]);
    let gitea = Gitea::new(&client, "git.example.com");
    let runs = block_on(gitea.ci_runs("t", "ada/engine", None)).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].id, 8);
    assert_eq!(runs[0].name, "ci.yml");
    assert_eq!(runs[0].title, "Bump the version");
    assert_eq!(runs[0].state, CheckState::Pending);
    assert_eq!(runs[0].created_at, "2026-12-02T09:00:00Z");
    assert_eq!(
        runs[0].url,
        "https://git.example.com/ada/engine/actions/runs/8"
    );
    assert_eq!(runs[1].state, CheckState::Failure);
    let jobs = block_on(gitea.ci_run_jobs("t", "ada/engine", 8)).unwrap();
    assert_eq!(
        jobs.iter().map(|job| job.name.as_str()).collect::<Vec<_>>(),
        ["test", "lint"]
    );
    assert_eq!(jobs[0].job, None);
    let error = block_on(gitea.cancel_ci_run("t", "ada/engine", 8)).unwrap_err();
    assert!(
        error.to_string().contains("can't cancel CI runs"),
        "{error}"
    );
    assert!(client.finished());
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
