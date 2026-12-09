//! CI runs waiting on a deployment approval: GitHub environments with
//! required reviewers, GitLab protected environments and Azure Pipelines
//! approval checks, against responses shaped like their documented ones.

mod recorded;

use bonsai_providers::{AzureDevOps, Bitbucket, GitHub, GitLab, Gitea, Method, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn sent(client: &Recorded, i: usize) -> serde_json::Value {
    serde_json::from_slice(&client.requests()[i].body).unwrap()
}

#[test]
fn github_says_a_run_waits_for_review_and_approves_its_environments() {
    let pending = "https://api.github.com/repos/ada/engine/actions/runs/12/pending_deployments";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/actions/runs?per_page=30",
            json(
                200,
                r#"{"total_count":1,"workflow_runs":[
  {"id":12,"name":"Deploy","display_title":"Ship 2.0","head_branch":"main","head_sha":"abc123",
   "event":"push","status":"waiting","conclusion":null,"created_at":"2026-12-02T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/12","actor":{"login":"grace"}}]}"#,
            ),
        ),
        (
            Method::Get,
            pending,
            json(
                200,
                r#"[{"environment":{"id":161171787,"node_id":"MDExOkVudmlyb25tZW50MTYxMTcxNzg3","name":"production",
   "url":"https://api.github.com/repos/ada/engine/environments/production",
   "html_url":"https://github.com/ada/engine/deployments/activity_log?environments_filter=production"},
  "wait_timer":30,"wait_timer_started_at":"2026-12-02T09:01:00Z","current_user_can_approve":true,
  "reviewers":[{"type":"User","reviewer":{"login":"ada","id":1}},
               {"type":"Team","reviewer":{"id":1,"name":"Ops","slug":"ops"}}]}]"#,
            ),
        ),
        (Method::Post, pending, json(200, "[]")),
        (Method::Post, pending, json(200, "[]")),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_approve_deployments());
    let runs = block_on(github.ci_runs("t", "ada/engine", None)).unwrap();
    assert!(runs[0].awaiting_approval);
    let approvals = block_on(github.pending_approvals("t", "ada/engine", 12)).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, "161171787");
    assert_eq!(approvals[0].environment, "production");
    assert_eq!(approvals[0].can_approve, Some(true));
    assert_eq!(approvals[0].reviewers, ["ada", "ops"]);
    block_on(github.review_deployments("t", "ada/engine", 12, &approvals, true, " Ship it! "))
        .unwrap();
    assert_eq!(
        sent(&client, 2),
        serde_json::json!({ "environment_ids": [161_171_787], "state": "approved", "comment": "Ship it!" })
    );
    // GitHub requires a comment, if empty.
    block_on(github.review_deployments("t", "ada/engine", 12, &approvals, false, "")).unwrap();
    assert_eq!(
        sent(&client, 3),
        serde_json::json!({ "environment_ids": [161_171_787], "state": "rejected", "comment": "" })
    );
    assert!(client.finished());
}

#[test]
fn gitlab_finds_the_pipelines_blocked_deployments_and_approves_each() {
    let project = "https://gitlab.com/api/v4/projects/team%2Fengine";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{project}/deployments?status=blocked&order_by=id&sort=desc&per_page=100"),
            json(
                200,
                r#"[{"id":42,"iid":2,"ref":"main","sha":"abc123","status":"blocked",
   "environment":{"id":9,"name":"production","external_url":"https://example.com"},
   "deployable":{"id":664,"status":"manual","pipeline":{"id":500,"ref":"main","sha":"abc123","status":"manual"}},
   "pending_approval_count":1,"approvals":[]},
  {"id":41,"iid":1,"ref":"main","sha":"def456","status":"blocked",
   "environment":{"id":9,"name":"production"},
   "deployable":{"id":600,"status":"manual","pipeline":{"id":499}}}]"#,
            ),
        ),
        (
            Method::Post,
            &format!("{project}/deployments/42/approval"),
            json(
                201,
                r#"{"user":{"id":100,"username":"ada"},"status":"approved","created_at":"2026-12-02T09:00:00Z","comment":"Looks good to me"}"#,
            ),
        ),
        (
            Method::Post,
            &format!("{project}/deployments/42/approval"),
            json(201, r#"{"status":"rejected"}"#),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_approve_deployments());
    let approvals = block_on(gitlab.pending_approvals("t", "team/engine", 500)).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, "42");
    assert_eq!(approvals[0].environment, "production");
    // GitLab says who may approve only when someone tries.
    assert_eq!(approvals[0].can_approve, None);
    block_on(gitlab.review_deployments(
        "t",
        "team/engine",
        500,
        &approvals,
        true,
        "Looks good to me",
    ))
    .unwrap();
    assert_eq!(
        sent(&client, 1),
        serde_json::json!({ "status": "approved", "comment": "Looks good to me" })
    );
    block_on(gitlab.review_deployments("t", "team/engine", 500, &approvals, false, " ")).unwrap();
    assert_eq!(
        sent(&client, 2),
        serde_json::json!({ "status": "rejected" })
    );
    assert!(client.finished());
}

#[test]
fn azure_reads_a_runs_approval_checks_from_its_timeline() {
    let project = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{project}/build/builds/300/timeline?api-version=7.1"),
            json(
                200,
                r#"{"records":[
  {"id":"s1","parentId":null,"type":"Stage","name":"Build","state":"completed","result":"succeeded","order":1},
  {"id":"s2","parentId":null,"type":"Stage","name":"Deploy to production","state":"pending","order":2},
  {"id":"c1","parentId":"s2","type":"Checkpoint","name":"Checkpoint","state":"inProgress"},
  {"id":"aab27959-a5be-4ee3-97ca-f19b3602cd2f","parentId":"c1","type":"Checkpoint.Approval","name":"Checkpoint.Approval","state":"inProgress"},
  {"id":"0b0b","parentId":"c1","type":"Checkpoint.Approval","name":"Checkpoint.Approval","state":"completed","result":"succeeded"}
]}"#,
            ),
        ),
        (
            Method::Get,
            &format!(
                "{project}/pipelines/approvals?approvalIds=aab27959-a5be-4ee3-97ca-f19b3602cd2f&$expand=steps,permissions&api-version=7.1"
            ),
            json(
                200,
                r#"{"count":1,"value":[{"id":"aab27959-a5be-4ee3-97ca-f19b3602cd2f","status":"pending",
  "minRequiredApprovers":1,"instructions":"Check the release notes","permissions":"view, update, reassign",
  "steps":[{"assignedApprover":{"displayName":"Ada Lovelace","id":"d6245f20"},"status":"pending"},
           {"assignedApprover":{"displayName":"[Fiber Cloud]\\Release Approvers","id":"77aa"},"status":"pending"}]}]}"#,
            ),
        ),
        (
            Method::Patch,
            &format!("{project}/pipelines/approvals?api-version=7.1"),
            json(
                200,
                r#"{"count":1,"value":[{"id":"aab27959-a5be-4ee3-97ca-f19b3602cd2f","status":"approved"}]}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_approve_deployments());
    let approvals =
        block_on(azure.pending_approvals("pat", "fabrikam/Fiber Cloud/app", 300)).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, "aab27959-a5be-4ee3-97ca-f19b3602cd2f");
    assert_eq!(approvals[0].environment, "Deploy to production");
    assert_eq!(approvals[0].can_approve, Some(true));
    assert_eq!(
        approvals[0].reviewers,
        ["Ada Lovelace", "[Fiber Cloud]\\Release Approvers"]
    );
    block_on(azure.review_deployments(
        "pat",
        "fabrikam/Fiber Cloud/app",
        300,
        &approvals,
        true,
        "Approving",
    ))
    .unwrap();
    assert_eq!(
        sent(&client, 2),
        serde_json::json!([{ "approvalId": "aab27959-a5be-4ee3-97ca-f19b3602cd2f", "status": "approved", "comment": "Approving" }])
    );
    assert!(client.finished());
}

#[test]
fn azure_reads_no_approvals_for_a_run_without_waiting_checks() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds/301/timeline?api-version=7.1",
        json(
            200,
            r#"{"records":[{"id":"j1","type":"Job","name":"Build","state":"inProgress"}]}"#,
        ),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert_eq!(
        block_on(azure.pending_approvals("pat", "fabrikam/Fiber Cloud/app", 301)),
        Ok(Vec::new())
    );
    assert!(client.finished());
}

#[test]
fn gitea_forgejo_and_bitbucket_have_no_deployment_approvals() {
    let client = Recorded::new(Vec::new());
    assert!(!Gitea::new(&client, "codeberg.org").can_approve_deployments());
    assert!(!Bitbucket::new(&client).can_approve_deployments());
    let approvals = block_on(Bitbucket::new(&client).pending_approvals("t", "ada/engine", 1));
    assert_eq!(approvals, Ok(Vec::new()));
    assert!(
        block_on(Bitbucket::new(&client).review_deployments("t", "ada/engine", 1, &[], true, ""))
            .is_err()
    );
}

#[test]
fn gitlab_finds_a_blocked_deployment_past_the_first_hundred() {
    let project = "https://gitlab.com/api/v4/projects/team%2Fengine";
    let first = format!("{project}/deployments?status=blocked&order_by=id&sort=desc&per_page=100");
    let second = format!("{first}&page=2");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &first,
            recorded::with_header(
                json(
                    200,
                    r#"[{"id":90,"status":"blocked","environment":{"name":"production"},
   "deployable":{"pipeline":{"id":777}}}]"#,
                ),
                "link",
                &format!("<{second}>; rel=\"next\""),
            ),
        ),
        (
            Method::Get,
            &second,
            json(
                200,
                r#"[{"id":42,"status":"blocked","environment":{"name":"staging"},
   "deployable":{"pipeline":{"id":500}}}]"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let approvals = block_on(gitlab.pending_approvals("t", "team/engine", 500)).unwrap();
    // Only pipeline 500's, never the newer pipeline's production one.
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, "42");
    assert_eq!(approvals[0].environment, "staging");
    assert!(client.finished());
}

#[test]
fn azure_never_offers_an_approval_that_names_another_run() {
    let project = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{project}/build/builds/300/timeline?api-version=7.1"),
            json(
                200,
                r#"{"records":[
  {"id":"s2","type":"Stage","name":"Deploy","state":"pending"},
  {"id":"a1","parentId":"s2","type":"Checkpoint.Approval","state":"inProgress"},
  {"id":"a2","parentId":"s2","type":"Checkpoint.Approval","state":"inProgress"}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!(
                "{project}/pipelines/approvals?approvalIds=a1,a2&$expand=steps,permissions&api-version=7.1"
            ),
            json(
                200,
                r#"{"count":3,"value":[
  {"id":"a1","status":"pending","pipeline":{"id":"5","name":"app","owner":{"id":300,"name":"20261202.1"}}},
  {"id":"a2","status":"pending","pipeline":{"id":"5","name":"app","owner":{"id":299,"name":"20261201.4"}}},
  {"id":"zz","status":"pending"}]}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let approvals =
        block_on(azure.pending_approvals("pat", "fabrikam/Fiber Cloud/app", 300)).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, "a1");
    assert!(client.finished());
}

#[test]
fn github_sends_nothing_for_an_id_that_isnt_an_environments() {
    let client = Recorded::new(Vec::new());
    let github = GitHub::new(&client);
    let approval = |id: &str| bonsai_providers::PendingApproval {
        id: id.into(),
        environment: "production".into(),
        can_approve: Some(true),
        reviewers: Vec::new(),
    };
    let mixed = [approval("7"), approval("not-a-number")];
    assert!(block_on(github.review_deployments("t", "ada/engine", 12, &mixed, true, "")).is_err());
    assert!(block_on(github.review_deployments("t", "ada/engine", 12, &[], true, "")).is_err());
    assert_eq!(client.requests().len(), 0);
}
