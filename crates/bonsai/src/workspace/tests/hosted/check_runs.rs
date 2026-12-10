//! A pull request's checks against a fake of every host: one that is a
//! run of the host's own CI opens in CI Runs with its job's log, one
//! another service posted opens its page, and failed ones can be started
//! again wherever the host's runs can.

use bonsai_providers::{CheckState, ProviderKind};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{Fake, api, on_each_host, open_pulls};
use super::open_requests::{Host, asked, settle};
use super::parity::assert_no_error;
use crate::{
    hosted::{CheckTarget, Checks, HostedView},
    workspace::Section,
};

/// Gives pull request 1 the checks of run 42, which CI Runs lists with
/// its jobs `core` and `lint` (failed), and a status Jenkins posted.
/// Bitbucket's and Azure DevOps's check is the whole pipeline.
fn publish_checks(kind: ProviderKind, host: &Host) {
    match kind {
        ProviderKind::GitHub => {
            host.set(
                "/commits/abc1/check-runs",
                r#"{"total_count":2,"check_runs":[
  {"id":21,"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/actions/runs/42/job/21"},
  {"id":22,"name":"lint","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/42/job/22"}]}"#
                    .to_owned(),
            );
            host.set(
                "/commits/abc1/status",
                r#"{"state":"success","statuses":[{"context":"jenkins","state":"success","target_url":"https://ci.example.com/1"}]}"#
                    .to_owned(),
            );
        }
        ProviderKind::GitLab => host.set(
            "/repository/commits/abc1/statuses",
            r#"[{"id":21,"name":"core","status":"success","target_url":null,"pipeline_id":42},
 {"id":22,"name":"lint","status":"failed","target_url":null,"pipeline_id":42},
 {"id":30,"name":"jenkins","status":"success","target_url":"https://ci.example.com/1","pipeline_id":50}]"#
                .to_owned(),
        ),
        ProviderKind::Bitbucket => host.set(
            "/commit/abc1/statuses",
            r#"{"values":[{"key":"p42","name":"lint","state":"FAILED","url":"https://bitbucket.org/ada/engine/pipelines/results/42"},
 {"key":"jenkins","name":"jenkins","state":"SUCCESSFUL","url":"https://ci.example.com/1"}]}"#
                .to_owned(),
        ),
        ProviderKind::Gitea => host.set(
            "/commits/abc1/status",
            r#"{"state":"failure","statuses":[
 {"context":"CI / core (push)","status":"success","target_url":"/ada/engine/actions/runs/42/jobs/0"},
 {"context":"CI / lint (push)","status":"failure","target_url":"/ada/engine/actions/runs/42/jobs/1"},
 {"context":"jenkins","status":"success","target_url":"https://ci.example.com/1"}]}"#
                .to_owned(),
        ),
        ProviderKind::AzureDevOps => {
            host.set(
                "branchName=refs%2Fpull%2F1%2Fmerge",
                r#"{"count":1,"value":[{"id":42,"status":"completed","result":"failed","sourceBranch":"refs/pull/1/merge","sourceVersion":"m1","definition":{"id":10,"name":"lint"}}]}"#
                    .to_owned(),
            );
            host.set(
                "/pullRequests/1/statuses",
                r#"{"count":1,"value":[{"id":1,"state":"succeeded","context":{"name":"jenkins"},"targetUrl":"https://ci.example.com/1"}]}"#
                    .to_owned(),
            );
        }
    }
}

/// Where check `name` of pull request 1 is in its list, and what a
/// click on it opens.
fn check(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
    name: &str,
) -> (usize, CheckTarget) {
    view.read_with(cx, |view, _| {
        let Some(Checks::Loaded(checks)) = view.checks(1) else {
            panic!("the checks aren't in");
        };
        let at = checks
            .iter()
            .position(|check| check.name.contains(name))
            .unwrap_or_else(|| panic!("no check {name} in {checks:?}"));
        (at, view.check_target(&checks[at]))
    })
}

/// The id of the failed `lint` job of run 42, and of `core`, as each
/// host's CI Runs knows them.
fn job_ids(kind: ProviderKind) -> (&'static str, &'static str) {
    match kind {
        ProviderKind::Bitbucket => ("{s-2}", "{s-1}"),
        ProviderKind::AzureDevOps => ("9", "5"),
        _ => ("22", "21"),
    }
}

/// Before, a click on a check opened the browser on every host, though
/// CI Runs reads the same run's log.
fn a_check_opens_its_run_and_log_in_ci_runs(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| world.lint = "failure");
    publish_checks(kind, &fake.host);
    let (workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let (lint, target) = check(&view, cx, "lint");
    assert!(
        matches!(target, CheckTarget::Run { run: 42, .. }),
        "{kind:?}: {target:?}"
    );
    // Its row has no mark of a link that leaves; Jenkins's has.
    assert!(
        cx.debug_bounds(format!("hosted.check.{lint}").leak())
            .is_some()
    );
    assert!(
        cx.debug_bounds(format!("hosted.check.{lint}.external").leak())
            .is_none()
    );
    view.update(cx, |view, cx| view.open_check(lint, cx));
    settle(cx);
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::Runs,
        "{kind:?}"
    );
    let runs = workspace
        .read_with(cx, |w, _| w.runs_view())
        .expect("CI Runs shows");
    let shown = |cx: &mut VisualTestContext| {
        runs.read_with(cx, |runs, _| {
            (
                runs.selected().map(|run| run.id),
                runs.open_log().map(|(job, _)| job.to_owned()),
            )
        })
    };
    let (failed, passed) = job_ids(kind);
    assert_eq!(shown(cx), (Some(42), Some(failed.to_owned())), "{kind:?}");

    // A check that passed opens its own job's log, not the failed
    // one's, wherever a check is one job.
    if matches!(
        kind,
        ProviderKind::GitHub | ProviderKind::GitLab | ProviderKind::Gitea
    ) {
        cx.dispatch_action(crate::commands::ShowPullRequests);
        settle(cx);
        let (core, _) = check(&view, cx, "core");
        view.update(cx, |view, cx| view.open_check(core, cx));
        settle(cx);
        assert_eq!(workspace.read_with(cx, |w, _| w.section()), Section::Runs);
        assert_eq!(shown(cx), (Some(42), Some(passed.to_owned())), "{kind:?}");
    }
}
on_each_host!(a_check_opens_its_run_and_log_in_ci_runs);

fn another_services_status_still_opens_its_page(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    publish_checks(kind, &fake.host);
    let (workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let (jenkins, target) = check(&view, cx, "jenkins");
    assert_eq!(
        target,
        CheckTarget::Browser("https://ci.example.com/1".to_owned()),
        "{kind:?}"
    );
    assert!(
        cx.debug_bounds(format!("hosted.check.{jenkins}.external").leak())
            .is_some(),
        "{kind:?}: the row says it leaves Bonsai"
    );
    view.update(cx, |view, cx| view.open_check(jenkins, cx));
    settle(cx);
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::PullRequests
    );
}
on_each_host!(another_services_status_still_opens_its_page);

/// A run older than the ones CI Runs lists can't show there: its page
/// opens, and a line says why.
#[gpui_kit::test]
fn a_check_of_a_run_that_isnt_listed_says_so(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    fake.host.set(
        "/commits/abc1/check-runs",
        r#"{"total_count":1,"check_runs":[{"id":5,"name":"old","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/7/job/5"}]}"#
            .to_owned(),
    );
    let (workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.open_check(0, cx));
    settle(cx);
    let runs = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    runs.read_with(cx, |runs, _| {
        assert!(
            runs.notice().is_some_and(|note| note.contains("browser")),
            "{:?}",
            runs.notice()
        );
        // The newest run shows, as CI Runs opens.
        assert_eq!(runs.selected().map(|run| run.id), Some(42));
    });
}

/// Before, only GitHub and GitLab offered to start failed checks again.
fn failed_checks_start_again(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| world.lint = "failure");
    publish_checks(kind, &fake.host);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert!(
        view.read_with(cx, |view, _| view.can_rerun_checks()),
        "{kind:?}"
    );
    let state = view.read_with(cx, |view, _| match view.checks(1) {
        Some(Checks::Loaded(checks)) => crate::hosted::checks_summary(checks).0,
        other => panic!("{other:?}"),
    });
    assert_eq!(state, CheckState::Failure);
    // Bitbucket starts a pipeline again whole, and its button says so.
    assert_eq!(
        view.read_with(cx, |view, _| view.rerun_checks_label()),
        if kind == ProviderKind::Bitbucket {
            "Run Failed Pipelines Again"
        } else {
            "Re-run Failed Jobs"
        },
        "{kind:?}"
    );
    fake.host.take();
    view.update(cx, HostedView::rerun_failed_checks);
    settle(cx);
    assert_no_error(&view, cx);
    let sent: Vec<String> = asked(&fake.host.take(), api(kind))
        .into_iter()
        .filter(|asked| asked.starts_with("POST"))
        .collect();
    let started = match kind {
        ProviderKind::GitHub | ProviderKind::Gitea => "POST /actions/runs/42/rerun-failed-jobs",
        ProviderKind::GitLab => "POST /pipelines/42/retry",
        ProviderKind::Bitbucket => "POST /pipelines/",
        ProviderKind::AzureDevOps => "POST /build/builds/42",
    };
    assert_eq!(sent, [started], "{kind:?}");
}
on_each_host!(failed_checks_start_again);
