//! CI runs on GitHub Actions and GitLab pipelines, against responses shaped
//! like their documented ones.

mod recorded;

use bonsai_providers::{CheckState, GitHub, GitLab, Gitea, Method, Provider};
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
  {"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/actions/runs/10/job/1"},
  {"name":"macos","status":"completed","conclusion":"failure","html_url":null}
]}"#,
            ),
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
                r#"[{"name":"test","status":"canceled","web_url":"https://gitlab.com/team/engine/-/jobs/9"}]"#,
            ),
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
