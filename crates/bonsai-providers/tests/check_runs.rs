//! Which CI run (and job) each check on a commit belongs to, on every
//! host, so Bonsai can open it in CI Runs; every page of a long list of
//! checks; and running the failed ones again on the hosts that have no
//! call of their own for it.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, CheckState, Error, GitHub, GitLab, Gitea, Method, Provider,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

#[test]
fn github_names_the_actions_run_and_job_of_a_check() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100",
            json(
                200,
                r#"{"total_count":3,"check_runs":[
  {"id":7001,"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/actions/runs/41/job/7001"},
  {"id":7002,"name":"lint","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/runs/7002","details_url":"https://github.com/ada/engine/actions/runs/41/job/7002?pr=7"},
  {"id":7003,"name":"vercel","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/runs/7003","details_url":"https://vercel.com/ada/engine/abc"}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/status?per_page=100",
            json(
                200,
                r#"{"state":"success","statuses":[{"context":"ci/jenkins","state":"success","target_url":"https://ci.example.com/1"}]}"#,
            ),
        ),
    ]);
    let checks = block_on(GitHub::new(&client).checks("t", "ada/engine", "abc123")).unwrap();
    let got: Vec<_> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.run, c.job.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("core", Some(41), Some("7001")),
            ("lint", Some(41), Some("7002")),
            // Another app's check run, and a commit status: only their
            // own pages show them.
            ("vercel", None, None),
            ("ci/jenkins", None, None),
        ]
    );
    assert!(client.finished());
}

fn check_runs(range: std::ops::Range<u32>, total: u32) -> String {
    let runs: Vec<String> = range
        .map(|n| {
            format!(
                r#"{{"id":{n},"name":"job {n}","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/actions/runs/9/job/{n}"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"total_count":{total},"check_runs":[{}]}}"#,
        runs.join(",")
    )
}

/// A matrix build has more check runs than one page holds: before, the
/// ones after the first 100 went unshown, a failed one among them.
#[test]
fn github_reads_every_page_of_check_runs() {
    let first = "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100";
    let second =
        "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100&page=2";
    let client = Recorded::new(vec![
        (Method::Get, first, json(200, &check_runs(0..100, 130))),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/status?per_page=100",
            json(200, r#"{"state":"success","statuses":[]}"#),
        ),
        (Method::Get, second, json(200, &check_runs(100..130, 130))),
    ]);
    let checks = block_on(GitHub::new(&client).checks("t", "ada/engine", "abc123")).unwrap();
    assert_eq!(checks.len(), 130);
    assert_eq!(checks[129].name, "job 129");
    assert!(client.finished());
}

#[test]
fn gitlab_names_the_pipeline_and_job_of_a_status_and_reads_every_page() {
    let first = "https://gitlab.com/api/v4/projects/team%2Fengine/repository/commits/abc123/statuses?per_page=100";
    let second = "https://gitlab.com/api/v4/projects/team%2Fengine/repository/commits/abc123/statuses?per_page=100&page=2";
    let client = Recorded::new(vec![
        (
            Method::Get,
            first,
            with_header(
                json(
                    200,
                    r#"[
  {"id":501,"name":"test","status":"failed","target_url":null,"pipeline_id":90},
  {"id":502,"name":"build","status":"success","target_url":"https://gitlab.com/team/engine/-/jobs/502","pipeline_id":90},
  {"id":503,"name":"sonar","status":"success","target_url":"https://sonar.example.com/7","pipeline_id":91}]"#,
                ),
                "Link",
                &format!(r#"<{second}>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            second,
            json(
                200,
                r#"[{"id":504,"name":"deploy","status":"manual","target_url":null,"pipeline_id":90}]"#,
            ),
        ),
    ]);
    let checks = block_on(GitLab::new(&client).checks("t", "team/engine", "abc123")).unwrap();
    let got: Vec<_> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.run, c.job.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("test", Some(90), Some("501")),
            ("build", Some(90), Some("502")),
            // A status another service posted: its pipeline holds no job
            // to read.
            ("sonar", None, None),
            ("deploy", Some(90), Some("504")),
        ]
    );
    assert!(client.finished());
}

const BITBUCKET_STATUSES: &str = r#"{"values":[
  {"key":"-1126903161","name":"Pipeline #42 for feature","state":"FAILED","url":"https://bitbucket.org/analytical/engine/addon/pipelines/home#!/results/42"},
  {"key":"p41","name":"Pipeline #41 for feature","state":"SUCCESSFUL","url":"https://bitbucket.org/analytical/engine/pipelines/results/41"},
  {"key":"jenkins","name":"Jenkins","state":"FAILED","url":"https://ci.example.com/results/7"}]}"#;

const BITBUCKET_PIPELINES: &str = r#"{"values":[
  {"uuid":"{p-42}","build_number":42,"created_on":"2026-12-02T09:00:00Z","target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{"hash":"abc123def456"}},"trigger":{"type":"pipeline_trigger_push","name":"PUSH"},"state":{"name":"COMPLETED","result":{"name":"FAILED"}}}]}"#;

#[test]
fn bitbucket_names_the_pipeline_of_a_status_and_starts_the_failed_ones_again() {
    let statuses = "https://api.bitbucket.org/2.0/repositories/analytical/engine/commit/abc123/statuses?pagelen=100";
    let client = Recorded::new(vec![
        (Method::Get, statuses, json(200, BITBUCKET_STATUSES)),
        (Method::Get, statuses, json(200, BITBUCKET_STATUSES)),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pipelines/?sort=-created_on&pagelen=100",
            json(200, BITBUCKET_PIPELINES),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pipelines/",
            json(201, "{}"),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let checks = block_on(bitbucket.checks("t", "analytical/engine", "abc123")).unwrap();
    let runs: Vec<_> = checks.iter().map(|c| c.run).collect();
    assert_eq!(runs, [Some(42), Some(41), None]);

    assert!(bitbucket.can_rerun_checks());
    let started = block_on(bitbucket.rerun_failed_checks("t", "analytical/engine", "abc123"));
    assert_eq!(started.unwrap(), 1, "only the failed pipeline");
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[3].body).unwrap();
    assert_eq!(sent["target"]["ref_name"], "feature");
    assert!(client.finished());
}

const GITEA_STATUS: &str = r#"{"state":"failure","statuses":[
  {"context":"CI / core (push)","status":"success","target_url":"/ada/engine/actions/runs/7/jobs/0"},
  {"context":"CI / lint (push)","status":"failure","target_url":"https://gitea.example.com/ada/engine/actions/runs/7/jobs/1"},
  {"context":"Docs / build (push)","status":"failure","target_url":"/ada/engine/actions/runs/3/jobs/0"},
  {"context":"drone","status":"failure","target_url":"https://drone.example.com/ada/engine/9"}]}"#;

/// Run 42 is the repository's seventh: its page, and the statuses, name
/// it by that number, the API by its id.
const GITEA_RUNS: &str = r#"{"total_count":1,"workflow_runs":[
  {"id":42,"html_url":"https://gitea.example.com/ada/engine/actions/runs/7","display_title":"Add the sync bar","path":"ci.yml@refs/heads/feature","event":"push","run_number":7,"head_sha":"abc1","head_branch":"feature","status":"completed","conclusion":"failure"}]}"#;

#[test]
fn gitea_names_the_actions_run_of_a_status_and_runs_its_failed_jobs_again() {
    let status = "https://gitea.example.com/api/v1/repos/ada/engine/commits/abc1/status";
    let runs = "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs?limit=30";
    let client = Recorded::new(vec![
        (Method::Get, status, json(200, GITEA_STATUS)),
        (Method::Get, runs, json(200, GITEA_RUNS)),
        (Method::Get, status, json(200, GITEA_STATUS)),
        (Method::Get, runs, json(200, GITEA_RUNS)),
        (
            Method::Post,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs/42/rerun-failed-jobs",
            json(201, "{}"),
        ),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    let checks = block_on(gitea.checks("t", "ada/engine", "abc1")).unwrap();
    let got: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.run)).collect();
    assert_eq!(
        got,
        [
            ("CI / core (push)", Some(42)),
            ("CI / lint (push)", Some(42)),
            // A run the list of runs doesn't hold, and another service's.
            ("Docs / build (push)", None),
            ("drone", None),
        ]
    );
    assert!(gitea.can_rerun_checks());
    let started = block_on(gitea.rerun_failed_checks("t", "ada/engine", "abc1")).unwrap();
    assert_eq!(started, 1);
    assert!(client.finished());
}

/// Statuses that name no Actions run cost no second request, and a
/// server whose runs can't be listed still shows its checks.
#[test]
fn gitea_reads_runs_only_for_actions_statuses() {
    let status = "https://gitea.example.com/api/v1/repos/ada/engine/commits/abc1/status";
    let client = Recorded::new(vec![(
        Method::Get,
        status,
        json(
            200,
            r#"{"statuses":[{"context":"drone","status":"success","target_url":"https://drone.example.com/9"}]}"#,
        ),
    )]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    let checks = block_on(gitea.checks("t", "ada/engine", "abc1")).unwrap();
    assert_eq!(checks[0].run, None);
    assert!(client.finished());

    let client = Recorded::new(vec![
        (Method::Get, status, json(200, GITEA_STATUS)),
        (
            Method::Get,
            "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs?limit=30",
            json(403, r#"{"message":"forbidden"}"#),
        ),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    let checks = block_on(gitea.checks("t", "ada/engine", "abc1")).unwrap();
    assert_eq!(checks.len(), 4);
    assert!(checks.iter().all(|c| c.run.is_none()));
    assert_eq!(checks[1].state, CheckState::Failure);
    assert!(client.finished());
}

const AZURE_FULL: &str = "fabrikam/Fiber Cloud/app";
const AZURE_REPO: &str = r#"{"id":"3411ebc1-d5aa-464f-9615-0b527bc66719","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"},"defaultBranch":"refs/heads/main","remoteUrl":"https://fabrikam@dev.azure.com/fabrikam/Fiber%20Cloud/_git/app"}"#;

#[test]
fn azure_names_the_build_of_a_check_and_retries_a_pull_requests_failed_builds() {
    let repo = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app";
    let builds = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds";
    let query = "repositoryId=3411ebc1-d5aa-464f-9615-0b527bc66719&repositoryType=TfsGit&queryOrder=queueTimeDescending&$top=50";
    let merge = format!("{builds}?{query}&branchName=refs%2Fpull%2F22%2Fmerge&api-version=7.1");
    let all = format!("{builds}?{query}&api-version=7.1");
    // The pull request's validation build runs on its merge commit, not
    // on its head: only the pull request's own checks find it.
    let merge_builds = r#"{"count":1,"value":[
 {"id":410,"status":"completed","result":"failed","sourceBranch":"refs/pull/22/merge","sourceVersion":"m1","definition":{"id":9,"name":"PR validation"}}]}"#;
    let head_builds = r#"{"count":1,"value":[
 {"id":402,"status":"completed","result":"succeeded","sourceBranch":"refs/heads/work","sourceVersion":"ae875f1","definition":{"id":7,"name":"CI"}}]}"#;
    let statuses = r#"{"value":[{"id":2,"state":"failed","context":{"name":"scan","genre":"security"},"targetUrl":"https://scan.example.com/2"}],"count":1}"#;
    let repo_url = format!("{repo}?api-version=7.1");
    let statuses_url = format!("{repo}/pullRequests/22/statuses?api-version=7.1");
    let read = || {
        vec![
            (Method::Get, repo_url.as_str(), json(200, AZURE_REPO)),
            (Method::Get, merge.as_str(), json(200, merge_builds)),
            (Method::Get, all.as_str(), json(200, head_builds)),
            (Method::Get, statuses_url.as_str(), json(200, statuses)),
        ]
    };
    let retry = format!("{builds}/410?retry=true&api-version=7.1");
    let mut script = read();
    // Running again reads the builds, not what other services posted.
    script.extend(read().into_iter().take(3));
    script.push((Method::Patch, retry.as_str(), json(200, "{}")));
    let client = Recorded::new(script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let checks = block_on(azure.pull_checks("pat", AZURE_FULL, 22, "ae875f1")).unwrap();
    let got: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.run)).collect();
    assert_eq!(
        got,
        [
            ("CI", Some(402)),
            ("PR validation", Some(410)),
            ("security/scan", None),
        ]
    );
    assert!(azure.can_rerun_checks());
    let started =
        block_on(azure.rerun_failed_pull_checks("pat", AZURE_FULL, 22, "ae875f1")).unwrap();
    assert_eq!(started, 1);
    assert!(client.finished());
}

/// With no failed run to start, the hosts say so rather than nothing.
#[test]
fn says_when_no_failed_check_is_a_run_it_can_start() {
    let statuses = "https://api.bitbucket.org/2.0/repositories/analytical/engine/commit/abc123/statuses?pagelen=100";
    let client = Recorded::new(vec![(
        Method::Get,
        statuses,
        json(
            200,
            r#"{"values":[{"key":"jenkins","name":"Jenkins","state":"FAILED","url":"https://ci.example.com/results/7"}]}"#,
        ),
    )]);
    let refused =
        block_on(Bitbucket::new(&client).rerun_failed_checks("t", "analytical/engine", "abc123"));
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert!(client.finished());
}

/// A status that links to another repository's pipeline named a pipeline
/// of this one by the same number, and Re-run started that one.
#[test]
fn bitbucket_takes_no_pipeline_from_another_repositorys_link() {
    let statuses = "https://api.bitbucket.org/2.0/repositories/analytical/engine/commit/abc123/statuses?pagelen=100";
    let client = Recorded::new(vec![(
        Method::Get,
        statuses,
        json(
            200,
            r#"{"values":[
  {"key":"a","name":"Other repository","state":"FAILED","url":"https://bitbucket.org/other/tool/pipelines/results/42"},
  {"key":"b","name":"Other, old link","state":"FAILED","url":"https://bitbucket.org/other/tool/addon/pipelines/home#!/results/42"},
  {"key":"c","name":"Deeper","state":"FAILED","url":"https://bitbucket.org/analytical/engine/src/pipelines/results/42"},
  {"key":"d","name":"Elsewhere","state":"FAILED","url":"https://bitbucket.org.example.com/analytical/engine/pipelines/results/42"},
  {"key":"e","name":"Own","state":"FAILED","url":"https://bitbucket.org/Analytical/Engine/pipelines/results/42/steps/%7Bs%7D"}]}"#,
        ),
    )]);
    let checks =
        block_on(Bitbucket::new(&client).checks("t", "analytical/engine", "abc123")).unwrap();
    let runs: Vec<_> = checks.iter().map(|c| c.run).collect();
    assert_eq!(runs, [None, None, None, None, Some(42)]);
    assert!(client.finished());
}

const BITBUCKET_PULL: &str =
    r#"{"id":7,"source":{"branch":{"name":"feature"},"commit":{"hash":"abc123"}}}"#;

/// Other failed pipelines on the pull request's head commit (another
/// branch at the same commit, a custom pipeline somebody started by
/// hand) were started again with the pull request's own.
#[test]
fn bitbucket_starts_only_the_pull_requests_own_failed_pipelines() {
    let repo = "https://api.bitbucket.org/2.0/repositories/analytical/engine";
    let statuses = format!("{repo}/commit/abc123/statuses?pagelen=100");
    let pull = format!("{repo}/pullrequests/7");
    let pipelines = format!("{repo}/pipelines/?sort=-created_on&pagelen=100");
    let start = format!("{repo}/pipelines/");
    let status = |n: u32| {
        format!(
            r#"{{"key":"p{n}","name":"Pipeline #{n}","state":"FAILED","url":"https://bitbucket.org/analytical/engine/pipelines/results/{n}"}}"#
        )
    };
    let all: Vec<String> = (40..=46).map(status).collect();
    let statuses_body = format!(r#"{{"values":[{}]}}"#, all.join(","));
    let failed = r#""state":{"name":"COMPLETED","result":{"name":"FAILED"}}"#;
    let pipelines_body = format!(
        r#"{{"values":[
  {{"uuid":"{{p-46}}","build_number":46,"target":{{"type":"pipeline_pullrequest_target","source":"feature","destination":"main","commit":{{"hash":"abc123def4567890"}},"pullrequest":{{"id":7}},"selector":{{"type":"pull-requests","pattern":"**"}}}},"trigger":{{"type":"pipeline_trigger_push","name":"PUSH"}},{failed}}},
  {{"uuid":"{{p-45}}","build_number":45,"target":{{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{{"hash":"abc123def4567890"}},"selector":{{"type":"branches","pattern":"feature"}}}},"trigger":{{"type":"pipeline_trigger_push","name":"PUSH"}},{failed}}},
  {{"uuid":"{{p-44}}","build_number":44,"target":{{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"release","commit":{{"hash":"abc123def4567890"}}}},"trigger":{{"type":"pipeline_trigger_push","name":"PUSH"}},{failed}}},
  {{"uuid":"{{p-43}}","build_number":43,"target":{{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{{"hash":"abc123def4567890"}},"selector":{{"type":"custom","pattern":"deploy-to-production"}}}},"trigger":{{"type":"pipeline_trigger_manual","name":"MANUAL"}},{failed}}},
  {{"uuid":"{{p-42}}","build_number":42,"target":{{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{{"hash":"abc123def4567890"}}}},"trigger":{{"type":"pipeline_trigger_manual","name":"MANUAL"}},{failed}}},
  {{"uuid":"{{p-41}}","build_number":41,"target":{{"type":"pipeline_pullrequest_target","source":"feature","destination":"main","commit":{{"hash":"abc123def4567890"}},"pullrequest":{{"id":8}}}},"trigger":{{"type":"pipeline_trigger_push","name":"PUSH"}},{failed}}},
  {{"uuid":"{{p-40}}","build_number":40,"target":{{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{{"hash":"0ld0ld0ld0ld"}}}},"trigger":{{"type":"pipeline_trigger_push","name":"PUSH"}},{failed}}}]}}"#
    );
    let client = Recorded::new(vec![
        (Method::Get, statuses.as_str(), json(200, &statuses_body)),
        (Method::Get, pull.as_str(), json(200, BITBUCKET_PULL)),
        (Method::Get, pipelines.as_str(), json(200, &pipelines_body)),
        (Method::Post, start.as_str(), json(201, "{}")),
        (Method::Post, start.as_str(), json(201, "{}")),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let started =
        block_on(bitbucket.rerun_failed_pull_checks("t", "analytical/engine", 7, "abc123"));
    // The pull request's own pipeline and its branch's: not the other
    // branch's (44), the custom one (43), the one started by hand (42),
    // another pull request's (41) or one of another commit (40).
    assert_eq!(started.unwrap(), 2);
    let requests = client.requests();
    let sent =
        |at: usize| -> serde_json::Value { serde_json::from_slice(&requests[at].body).unwrap() };
    assert_eq!(sent(3)["target"]["ref_name"], "feature");
    assert_eq!(sent(3)["target"]["selector"]["type"], "branches");
    assert_eq!(sent(4)["target"]["pullrequest"]["id"], 7);
    assert!(client.finished());
}

/// A commit's failed pipelines, started from its checks in History:
/// only pipelines of that commit, and none that was custom or started
/// by hand.
#[test]
fn bitbucket_starts_a_commits_failed_pipelines_but_no_custom_one() {
    let repo = "https://api.bitbucket.org/2.0/repositories/analytical/engine";
    let statuses = format!("{repo}/commit/abc123/statuses?pagelen=100");
    let pipelines = format!("{repo}/pipelines/?sort=-created_on&pagelen=100");
    let start = format!("{repo}/pipelines/");
    let statuses_body = r#"{"values":[
  {"key":"p42","name":"Pipeline #42","state":"FAILED","url":"https://bitbucket.org/analytical/engine/pipelines/results/42"},
  {"key":"p43","name":"Pipeline #43","state":"FAILED","url":"https://bitbucket.org/analytical/engine/pipelines/results/43"}]}"#;
    let pipelines_body = r#"{"values":[
  {"uuid":"{p-43}","build_number":43,"target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{"hash":"abc123def"},"selector":{"type":"custom","pattern":"deploy"}},"trigger":{"type":"pipeline_trigger_manual","name":"MANUAL"},"state":{"name":"COMPLETED","result":{"name":"FAILED"}}},
  {"uuid":"{p-42}","build_number":42,"target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{"hash":"abc123def"}},"trigger":{"type":"pipeline_trigger_push","name":"PUSH"},"state":{"name":"COMPLETED","result":{"name":"FAILED"}}}]}"#;
    let client = Recorded::new(vec![
        (Method::Get, statuses.as_str(), json(200, statuses_body)),
        (Method::Get, pipelines.as_str(), json(200, pipelines_body)),
        (Method::Post, start.as_str(), json(201, "{}")),
    ]);
    let started =
        block_on(Bitbucket::new(&client).rerun_failed_checks("t", "analytical/engine", "abc123"));
    assert_eq!(started.unwrap(), 1);
    assert!(client.finished());
}

/// Bitbucket starts the whole pipeline again, and says so.
#[test]
fn the_hosts_say_what_running_failed_checks_again_starts() {
    let client = Recorded::new(vec![]);
    assert_eq!(
        Bitbucket::new(&client).rerun_checks_label(),
        "Run Failed Pipelines Again"
    );
    assert_eq!(
        GitHub::new(&client).rerun_checks_label(),
        "Re-run Failed Jobs"
    );
    assert_eq!(
        Gitea::new(&client, "gitea.example.com").rerun_checks_label(),
        "Re-run Failed Jobs"
    );
}

/// A check run whose link reads like an Actions run's but is another
/// repository's, or another site's, named a run of this repository.
#[test]
fn github_takes_no_run_from_another_repositorys_link() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100",
            json(
                200,
                r#"{"total_count":4,"check_runs":[
  {"id":1,"name":"own","status":"completed","conclusion":"failure","html_url":"https://github.com/Ada/Engine/actions/runs/41/job/7001"},
  {"id":2,"name":"other repository","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/runs/2","details_url":"https://github.com/other/tool/actions/runs/41/job/7002"},
  {"id":3,"name":"other site","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/runs/3","details_url":"https://ci.example.com/ada/engine/actions/runs/41/job/7003"},
  {"id":4,"name":"longer name","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/runs/4","details_url":"https://github.com/ada/engine-tools/actions/runs/41/job/7004"}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/commits/abc123/status?per_page=100",
            json(200, r#"{"state":"failure","statuses":[]}"#),
        ),
    ]);
    let checks = block_on(GitHub::new(&client).checks("t", "ada/engine", "abc123")).unwrap();
    let got: Vec<_> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.run, c.job.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("own", Some(41), Some("7001")),
            ("other repository", None, None),
            ("other site", None, None),
            ("longer name", None, None),
        ]
    );
    assert!(client.finished());
}

/// A failed check run past the first 100 wasn't run again: Re-run read
/// one page.
#[test]
fn github_runs_again_failed_checks_on_every_page() {
    let first = "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100";
    let second =
        "https://api.github.com/repos/ada/engine/commits/abc123/check-runs?per_page=100&page=2";
    let failed = r#"{"total_count":101,"check_runs":[{"id":500,"name":"late","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/77/job/500"}]}"#;
    let client = Recorded::new(vec![
        (Method::Get, first, json(200, &check_runs(0..100, 101))),
        (Method::Get, second, json(200, failed)),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/actions/runs/77/rerun-failed-jobs",
            json(201, "{}"),
        ),
    ]);
    let started = block_on(GitHub::new(&client).rerun_failed_checks("t", "ada/engine", "abc123"));
    assert_eq!(started.unwrap(), 1);
    assert!(client.finished());
}

/// A status that links to run 7 of another repository, and a run the
/// server sent no commit for, matched this repository's run 7.
#[test]
fn gitea_matches_a_run_by_its_whole_page_and_its_commit() {
    let status = "https://gitea.example.com/api/v1/repos/ada/engine/commits/abc1/status";
    let runs = "https://gitea.example.com/api/v1/repos/ada/engine/actions/runs?limit=30";
    let statuses = r#"{"state":"failure","statuses":[
  {"context":"own","status":"failure","target_url":"/ada/engine/actions/runs/7/jobs/1"},
  {"context":"own, in full","status":"failure","target_url":"https://gitea.example.com/ada/engine/actions/runs/7/jobs/1"},
  {"context":"other repository","status":"failure","target_url":"/other/tool/actions/runs/7/jobs/0"},
  {"context":"other server","status":"failure","target_url":"https://ci.example.com/ada/engine/actions/runs/7/jobs/0"},
  {"context":"no commit","status":"failure","target_url":"/ada/engine/actions/runs/8/jobs/0"}]}"#;
    let listed = r#"{"total_count":2,"workflow_runs":[
  {"id":43,"html_url":"https://gitea.example.com/ada/engine/actions/runs/8","path":"ci.yml@refs/heads/feature","event":"push","run_number":8,"head_branch":"feature","status":"completed","conclusion":"failure"},
  {"id":42,"html_url":"https://gitea.example.com/ada/engine/actions/runs/7","path":"ci.yml@refs/heads/feature","event":"push","run_number":7,"head_sha":"abc1","head_branch":"feature","status":"completed","conclusion":"failure"}]}"#;
    let client = Recorded::new(vec![
        (Method::Get, status, json(200, statuses)),
        (Method::Get, runs, json(200, listed)),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    let checks = block_on(gitea.checks("t", "ada/engine", "abc1")).unwrap();
    let got: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.run)).collect();
    assert_eq!(
        got,
        [
            ("own", Some(42)),
            ("own, in full", Some(42)),
            ("other repository", None),
            ("other server", None),
            ("no commit", None),
        ]
    );
    assert!(client.finished());
}

const GITEA_PULL: &str = r#"{"number":5,"title":"Sync bar","state":"open","head":{"ref":"feature","sha":"abc1","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","sha":"000","repo":{"full_name":"ada/engine"}}}"#;

fn gitea_run(id: u64, number: u64, event: &str, branch: &str) -> String {
    format!(
        r#"{{"id":{id},"html_url":"https://gitea.example.com/ada/engine/actions/runs/{number}","path":"ci.yml","event":"{event}","run_number":{number},"head_sha":"abc1","head_branch":"{branch}","status":"completed","conclusion":"failure"}}"#
    )
}

fn gitea_failed_statuses(numbers: &[u64]) -> String {
    let statuses: Vec<String> = numbers
        .iter()
        .map(|n| {
            format!(
                r#"{{"context":"CI {n}","status":"failure","target_url":"/ada/engine/actions/runs/{n}/jobs/0"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"state":"failure","statuses":[{}]}}"#,
        statuses.join(",")
    )
}

/// Failed runs on the pull request's head commit that aren't the pull
/// request's (a tag pushed at the same commit, a nightly schedule) were
/// run again with it.
#[test]
fn gitea_runs_again_only_the_pull_requests_failed_runs() {
    let repo = "https://gitea.example.com/api/v1/repos/ada/engine";
    let status = format!("{repo}/commits/abc1/status");
    let runs = format!("{repo}/actions/runs?limit=30");
    let pull = format!("{repo}/pulls/5");
    let listed = format!(
        r#"{{"workflow_runs":[{},{},{},{},{}]}}"#,
        gitea_run(105, 15, "pull_request", "#5"),
        gitea_run(104, 14, "push", "feature"),
        gitea_run(103, 13, "push", "v1.0"),
        gitea_run(102, 12, "schedule", "main"),
        gitea_run(101, 11, "pull_request", "#6"),
    );
    let statuses = gitea_failed_statuses(&[11, 12, 13, 14, 15]);
    let rerun = |id: u64| format!("{repo}/actions/runs/{id}/rerun-failed-jobs");
    let (first, second) = (rerun(104), rerun(105));
    let client = Recorded::new(vec![
        (Method::Get, status.as_str(), json(200, &statuses)),
        (Method::Get, runs.as_str(), json(200, &listed)),
        (Method::Get, pull.as_str(), json(200, GITEA_PULL)),
        (Method::Post, first.as_str(), json(201, "{}")),
        (Method::Post, second.as_str(), json(201, "{}")),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    let started = block_on(gitea.rerun_failed_pull_checks("t", "ada/engine", 5, "abc1"));
    assert_eq!(started.unwrap(), 2);
    assert!(client.finished());
}

/// One run that couldn't be started stopped the rest from being tried,
/// and nothing said how many had started.
#[test]
fn says_how_many_runs_started_when_some_could_not() {
    let repo = "https://gitea.example.com/api/v1/repos/ada/engine";
    let status = format!("{repo}/commits/abc1/status");
    let runs = format!("{repo}/actions/runs?limit=30");
    let listed = format!(
        r#"{{"workflow_runs":[{},{},{}]}}"#,
        gitea_run(103, 13, "push", "feature"),
        gitea_run(102, 12, "push", "feature"),
        gitea_run(101, 11, "push", "feature"),
    );
    let statuses = gitea_failed_statuses(&[11, 12, 13]);
    let rerun = |id: u64| format!("{repo}/actions/runs/{id}/rerun-failed-jobs");
    let (first, second, third) = (rerun(101), rerun(102), rerun(103));
    let client = Recorded::new(vec![
        (Method::Get, status.as_str(), json(200, &statuses)),
        (Method::Get, runs.as_str(), json(200, &listed)),
        (
            Method::Post,
            first.as_str(),
            json(403, r#"{"message":"This run is too old to run again."}"#),
        ),
        (Method::Post, second.as_str(), json(201, "{}")),
        (Method::Post, third.as_str(), json(201, "{}")),
    ]);
    let gitea = Gitea::new(&client, "gitea.example.com");
    let error = block_on(gitea.rerun_failed_checks("t", "ada/engine", "abc1")).unwrap_err();
    assert!(client.finished(), "every run is tried");
    assert_eq!(
        error.to_string(),
        "Started 2 of 3 failed runs again. This run is too old to run again."
    );
    assert_eq!(error.runs_started(), 2);
}

/// Builds of an older iteration of the pull request, and a build of its
/// head commit that wasn't made for a pull request (the branch's own
/// CI), were retried with the pull request's.
#[test]
fn azure_retries_only_the_builds_of_the_pull_requests_current_iteration() {
    let repo = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app";
    let builds = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds";
    let query = "repositoryId=3411ebc1-d5aa-464f-9615-0b527bc66719&repositoryType=TfsGit&queryOrder=queueTimeDescending&$top=50";
    let merge = format!("{builds}?{query}&branchName=refs%2Fpull%2F22%2Fmerge&api-version=7.1");
    let all = format!("{builds}?{query}&api-version=7.1");
    let merge_builds = r#"{"count":2,"value":[
 {"id":410,"status":"completed","result":"failed","reason":"pullRequest","sourceBranch":"refs/pull/22/merge","sourceVersion":"m2","triggerInfo":{"pr.number":"22","pr.sourceSha":"ae875f1"},"definition":{"id":9,"name":"PR validation"}},
 {"id":405,"status":"completed","result":"failed","reason":"pullRequest","sourceBranch":"refs/pull/22/merge","sourceVersion":"m1","triggerInfo":{"pr.number":"22","pr.sourceSha":"0ld0ld0"},"definition":{"id":8,"name":"Old lint"}}]}"#;
    let head_builds = r#"{"count":2,"value":[
 {"id":403,"status":"completed","result":"failed","reason":"pullRequest","sourceBranch":"refs/heads/work","sourceVersion":"ae875f1","triggerInfo":{"pr.number":"22","pr.sourceSha":"ae875f1"},"definition":{"id":6,"name":"Head as a pull request"}},
 {"id":402,"status":"completed","result":"failed","reason":"individualCI","sourceBranch":"refs/heads/work","sourceVersion":"ae875f1","definition":{"id":7,"name":"CI"}}]}"#;
    let repo_url = format!("{repo}?api-version=7.1");
    let retry = |id: u64| format!("{builds}/{id}?retry=true&api-version=7.1");
    let (first, second) = (retry(403), retry(410));
    let client = Recorded::new(vec![
        (Method::Get, repo_url.as_str(), json(200, AZURE_REPO)),
        (Method::Get, merge.as_str(), json(200, merge_builds)),
        (Method::Get, all.as_str(), json(200, head_builds)),
        (Method::Patch, first.as_str(), json(200, "{}")),
        (Method::Patch, second.as_str(), json(200, "{}")),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let started = block_on(azure.rerun_failed_pull_checks("pat", AZURE_FULL, 22, "ae875f1"));
    assert_eq!(started.unwrap(), 2);
    assert!(client.finished());
}
