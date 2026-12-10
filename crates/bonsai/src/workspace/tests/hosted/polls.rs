//! What's read again while it runs (the CI runs, a pull request's checks):
//! only while its screen shows, on through reads that fail, not before a
//! host that limits requests says to, and not once the window has long
//! been behind others. And what a sign-in that expired shows.

use std::time::Duration;

use bonsai_git::{Git, Repository};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::open_requests::{Host, asked, open_list, open_repository, settle};
use super::open_screens::{run, runs_host};
use super::{git, pull};
use crate::{commands, hosted::Checks};

const REMOTE: &str = "https://github.com/ada/engine.git";
const API: &str = "https://api.github.com/repos/ada/engine";

/// A pull request whose one check is running.
fn pulls_host() -> std::sync::Arc<Host> {
    Host::new(vec![
        (
            "/repos/ada/engine/pulls?",
            format!(
                "[{},{}]",
                pull(1, "feature", "ada/engine", false),
                pull(2, "other", "ada/engine", false)
            ),
        ),
        ("/pulls/1", pull(1, "feature", "ada/engine", false)),
        ("/pulls/2", pull(2, "other", "ada/engine", false)),
        (
            "/check-runs",
            r#"{"total_count":1,"check_runs":[{"name":"build","status":"in_progress","conclusion":null,"html_url":null}]}"#
                .to_owned(),
        ),
        ("/repos/ada/engine", r#"{"delete_branch_on_merge":false}"#.to_owned()),
        ("/graphql", r#"{"data":{}}"#.to_owned()),
    ])
}

/// Lets `seconds` pass, and returns what was asked for meanwhile.
fn after(cx: &mut VisualTestContext, host: &Host, seconds: u64) -> Vec<String> {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    settle(cx);
    asked(&host.take(), API)
}

/// How many requests for `ada/engine` go out in `polls` waits of 21
/// seconds.
fn requests(cx: &mut VisualTestContext, host: &Host, polls: usize) -> usize {
    (0..polls)
        .map(|_| {
            after(cx, host, 21)
                .iter()
                .filter(|asked| !asked.contains("/ada/other"))
                .count()
        })
        .sum()
}

/// Opens a second repository, `ada/other`, in another tab.
fn open_other(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    cx: &mut VisualTestContext,
    dir: &tempfile::TempDir,
) {
    let other = dir.path().canonicalize().unwrap().join("other");
    Repository::init(&Git::locate(None).unwrap(), &other, Some("main")).unwrap();
    git(&other, &["commit", "-q", "--allow-empty", "-m", "Start"]);
    git(
        &other,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/ada/other.git",
        ],
    );
    workspace.update(cx, |w, cx| w.open_path(&other, true, cx).unwrap());
    settle(cx);
}

#[gpui_kit::test]
fn a_failed_read_keeps_the_runs_and_the_watch(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    // In front throughout: reads would stop after half an hour behind.
    cx.update(|window, _| window.activate_window());
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.runs().len(),
                view.jobs().map(<[_]>::len),
                view.unavailable().map(str::to_owned),
                view.stale().map(str::to_owned),
            )
        })
    };
    assert_eq!(shown(cx), (3, Some(2), None, None));
    // The host fails one read of the runs. Before, that was the end:
    // "Bonsai could not read CI runs" in place of the list and the run,
    // and no read after it. Now the runs and the run stay, and say so.
    host.fail_once("/actions/runs");
    assert_eq!(after(cx, &host, 21), ["GET /actions/runs"]);
    assert_eq!(
        shown(cx),
        (
            3,
            Some(2),
            None,
            Some("github.com answered with HTTP 500.".to_owned())
        )
    );
    // The next read waits twice as long, then all is well again.
    assert_eq!(after(cx, &host, 21), Vec::<String>::new());
    assert_eq!(
        after(cx, &host, 20),
        ["GET /actions/runs", "GET /actions/runs/10/jobs 304"]
    );
    assert_eq!(shown(cx), (3, Some(2), None, None));
    assert_eq!(
        after(cx, &host, 21),
        ["GET /actions/runs 304", "GET /actions/runs/10/jobs 304"]
    );
    // A run's jobs that fail to read again stay too, and say so: before,
    // nothing said they were as last read.
    host.fail_once("/actions/runs/10/jobs");
    assert_eq!(after(cx, &host, 21).len(), 2);
    assert_eq!(
        shown(cx),
        (
            3,
            Some(2),
            None,
            Some("github.com answered with HTTP 500.".to_owned())
        )
    );
    // Read again, they're up to date.
    assert_eq!(after(cx, &host, 21).len(), 2);
    assert_eq!(shown(cx), (3, Some(2), None, None));
    // Offline for half an hour: a read after 40 seconds, 80, 160, then
    // every five minutes; 9 in all, where every 20 seconds is 90.
    host.fail("/actions/runs", usize::MAX, 0, &[]);
    assert_eq!(requests(cx, &host, 86), 9);
    assert!(shown(cx).3.unwrap().starts_with("Could not reach"));
    assert_eq!(shown(cx).0, 3);
    // Back online, the next read puts it right.
    host.recover();
    assert!(requests(cx, &host, 15) > 0);
    assert_eq!(shown(cx), (3, Some(2), None, None));
}

#[gpui_kit::test]
fn a_limited_host_is_asked_again_when_it_says(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    // GitHub limits a burst: ask again in ten minutes.
    host.fail("/actions/runs", 1, 429, &[("Retry-After", "600")]);
    assert_eq!(after(cx, &host, 21), ["GET /actions/runs"]);
    assert_eq!(
        view.read_with(cx, |view, _| view.stale().map(str::to_owned)),
        Some("GitHub is rate limiting requests. Try again in 10 minutes.".to_owned())
    );
    // Nothing for those ten minutes (28 reads, before), then the runs.
    assert_eq!(requests(cx, &host, 28), 0);
    assert_eq!(
        after(cx, &host, 21),
        ["GET /actions/runs", "GET /actions/runs/10/jobs 304"]
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.stale().map(str::to_owned)),
        None
    );
    // A sign-in that expired isn't asked about again: it says so, and
    // the runs stay.
    host.fail("/actions/runs", 1, 401, &[]);
    assert_eq!(after(cx, &host, 21), ["GET /actions/runs"]);
    assert_eq!(requests(cx, &host, 30), 0);
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.runs().len(),
            view.stale().map(str::to_owned)
        )),
        (
            3,
            Some("The sign-in has expired or was revoked. Sign in to github.com again.".to_owned())
        )
    );
}

#[gpui_kit::test]
fn runs_are_read_only_while_they_show(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    host.take();
    assert_eq!(requests(cx, &host, 3), 6);
    // Another repository's tab comes to the front, on CI Runs as the
    // first was. It was blank before: no view, nothing read. And the
    // first tab's runs went on being read behind it: 30 requests in five
    // minutes.
    open_other(&workspace, cx, &dir);
    let other = "https://api.github.com/repos/ada/other";
    let seen = host.take();
    assert!(
        asked(&seen, other).contains(&"GET /actions/runs".to_owned()),
        "{seen:?}"
    );
    assert!(workspace.read_with(cx, |w, _| w.runs_view()).is_some());
    assert_eq!(requests(cx, &host, 15), 0);
    // Back on the first tab, its runs are read at once, and on.
    cx.dispatch_action(commands::PreviousTab);
    settle(cx);
    let engine = |seen: Vec<String>| -> Vec<String> {
        seen.into_iter()
            .filter(|asked| !asked.contains("/ada/other"))
            .collect()
    };
    assert_eq!(
        engine(asked(&host.take(), API)),
        ["GET /actions/runs 304", "GET /actions/runs/10/jobs 304"]
    );
    assert_eq!(requests(cx, &host, 3), 6);
    // Welcome hides them too.
    cx.dispatch_action(commands::ShowWelcome);
    settle(cx);
    host.take();
    assert_eq!(requests(cx, &host, 15), 0);
    // Releases, chosen on one tab, shows on the other as it comes to
    // the front: blank before.
    cx.dispatch_action(commands::CloseTab);
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    host.take();
    cx.dispatch_action(commands::NextTab);
    settle(cx);
    assert!(workspace.read_with(cx, |w, _| w.releases_view()).is_some());
    assert_eq!(asked(&host.take(), other), ["GET /releases"]);
}

#[gpui_kit::test]
fn runs_stop_being_read_long_behind_other_windows(cx: &mut TestAppContext) {
    let host = runs_host();
    let (_workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    host.take();
    // Behind other windows, a run can still be watched beside an editor:
    // read on for half an hour, then not at all. An hour was 180 reads.
    cx.deactivate_window();
    settle(cx);
    let hour: usize = (0..180)
        .map(|_| {
            after(cx, &host, 20)
                .iter()
                .filter(|asked| *asked == "GET /actions/runs 304")
                .count()
        })
        .sum();
    assert_eq!(hour, 89);
    // Back in front, they're read at once, and on.
    cx.update(|window, _| window.activate_window());
    settle(cx);
    assert_eq!(
        asked(&host.take(), API),
        ["GET /actions/runs 304", "GET /actions/runs/10/jobs 304"]
    );
    assert_eq!(requests(cx, &host, 2), 4);
}

#[gpui_kit::test]
fn checks_are_read_only_while_their_pull_request_shows(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, dir, _) = open_list(cx, REMOTE, false, &host);
    let workspace = cx.update(|window, _| {
        window
            .root::<crate::workspace::Workspace>()
            .flatten()
            .unwrap()
    });
    // Two requests the host answers 304. Three before: its merge was
    // asked about with them every time (see
    // `a_pull_requests_merge_is_asked_about_when_its_checks_change`).
    let poll = [
        "GET /commits/abc1/check-runs 304",
        "GET /commits/abc1/status 304",
    ];
    assert_eq!(after(cx, &host, 21), poll);
    // On another screen its checks aren't read: 45 requests in five
    // minutes, before.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    host.take();
    assert_eq!(requests(cx, &host, 15), 0);
    // Shown again, they're read at once, and on.
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    assert_eq!(asked(&host.take(), API)[..2], poll[..2]);
    // (Its merge is asked about a moment after it shows, as before.)
    after(cx, &host, 5);
    assert_eq!(after(cx, &host, 21), poll);
    // Nor behind another repository's tab.
    open_other(&workspace, cx, &dir);
    host.take();
    assert_eq!(requests(cx, &host, 15), 0);
    cx.dispatch_action(commands::PreviousTab);
    settle(cx);
    assert_eq!(asked(&host.take(), API)[..2], poll[..2]);
    // Another pull request, then back within the wait: before, the
    // first one's checks were never read again, and stayed "running".
    view.update(cx, |view, cx| view.select(2, cx));
    settle(cx);
    host.take();
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    assert_eq!(asked(&host.take(), API)[..2], poll[..2]);
    after(cx, &host, 5);
    assert_eq!(after(cx, &host, 21), poll);
}

#[gpui_kit::test]
fn a_failed_read_keeps_the_checks_and_the_watch(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    let running = |cx: &mut VisualTestContext| {
        view.read_with(
            cx,
            |view, _| matches!(view.checks(1), Some(Checks::Loaded(checks)) if checks.len() == 1),
        )
    };
    let stale = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.checks_stale(1).map(str::to_owned))
    };
    // One read of the checks fails. Before, they were never read again:
    // "1 check running" for as long as the pull request stayed open.
    host.fail_once("/check-runs");
    assert!(after(cx, &host, 21).contains(&"GET /commits/abc1/check-runs".to_owned()));
    assert!(running(cx));
    // They say they weren't updated: before, nothing did.
    assert_eq!(
        stale(cx),
        Some("github.com answered with HTTP 500.".to_owned())
    );
    // Read again after twice the wait, then as before.
    assert_eq!(after(cx, &host, 21), Vec::<String>::new());
    assert!(after(cx, &host, 20).contains(&"GET /commits/abc1/check-runs".to_owned()));
    assert_eq!(stale(cx), None);
    assert!(after(cx, &host, 21).contains(&"GET /commits/abc1/check-runs 304".to_owned()));
    // A host that limits requests is asked again when it says: nothing
    // for five minutes.
    host.fail("/check-runs", 1, 429, &[("Retry-After", "300")]);
    assert!(after(cx, &host, 21).contains(&"GET /commits/abc1/check-runs".to_owned()));
    assert_eq!(requests(cx, &host, 14), 0);
    assert!(after(cx, &host, 21).contains(&"GET /commits/abc1/check-runs".to_owned()));
    assert!(running(cx));
    // A sign-in that expired isn't asked about again.
    host.fail("/check-runs", 1, 401, &[]);
    assert!(after(cx, &host, 21).contains(&"GET /commits/abc1/check-runs".to_owned()));
    assert_eq!(requests(cx, &host, 15), 0);
    assert!(running(cx));
    // Signed in again, they're read as the view shows again, and on:
    // before, they stayed unread.
    view.update(cx, crate::hosted::HostedView::activate);
    settle(cx);
    assert_eq!(check_reads(&asked(&host.take(), API)), 1);
    after(cx, &host, 5);
    assert_eq!(check_reads(&after(cx, &host, 21)), 1);
}

/// How many of `seen` read pull request 1's checks.
fn check_reads(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| asked.starts_with("GET /commits/abc1/check-runs"))
        .count()
}

/// How many of `seen` read the first page of the list.
fn list_reads(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| *asked == "GET /pulls" || *asked == "GET /pulls 304")
        .count()
}

/// Opens the Accounts sheet and closes it, as after signing in again.
fn sign_in_again(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    cx: &mut VisualTestContext,
) {
    let env = workspace.read_with(cx, |w, _| w.hosted_env.clone().unwrap());
    workspace.update_in(cx, |workspace, window, cx| {
        let accounts =
            crate::accounts::Accounts::load(env.accounts_path.clone(), env.store.clone());
        workspace.show_accounts_with(accounts, env.client.clone(), window, cx);
    });
    settle(cx);
    let sheet = workspace.read_with(cx, |w, _| w.accounts_sheet().cloned().unwrap());
    sheet.update(cx, |_, cx| {
        cx.emit(crate::accounts_sheet::AccountsEvent::Dismissed);
    });
    settle(cx);
}

#[gpui_kit::test]
fn signing_in_again_reads_the_runs_again(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    host.fail("/actions/runs", 1, 401, &[]);
    assert_eq!(after(cx, &host, 21), ["GET /actions/runs"]);
    assert_eq!(requests(cx, &host, 3), 0);
    // Before, only pull requests and issues were read again as the
    // Accounts sheet closed: the runs stayed unread.
    sign_in_again(&workspace, cx);
    let seen = asked(&host.take(), API);
    assert!(
        seen.iter()
            .any(|asked| asked.starts_with("GET /actions/runs")),
        "{seen:?}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.stale().map(str::to_owned)),
        None
    );
    assert_eq!(requests(cx, &host, 2), 4);
}

#[gpui_kit::test]
fn signing_in_again_reads_the_releases_again(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    host.fail("/releases", 1, 401, &[]);
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /releases"]);
    // Before, only pull requests and issues were read again as the
    // Accounts sheet closed: the releases stayed unread.
    sign_in_again(&workspace, cx);
    let seen = asked(&host.take(), API);
    assert_eq!(
        seen.iter()
            .filter(|asked| *asked == "GET /releases")
            .count(),
        1,
        "{seen:?}"
    );
    let view = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
    assert!(view.read_with(cx, |view, _| view.releases().is_empty()));
}

#[gpui_kit::test]
fn runs_shown_again_wait_for_a_limited_host(cx: &mut TestAppContext) {
    let host = runs_host();
    let (_workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    host.take();
    // Ask again in ten minutes.
    host.fail("/actions/runs", 1, 429, &[("Retry-After", "600")]);
    assert_eq!(after(cx, &host, 21), ["GET /actions/runs"]);
    // Another screen, and back a minute on: before, the runs were read
    // at once, as the host had said not to.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    after(cx, &host, 60);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    assert_eq!(asked(&host.take(), API), Vec::<String>::new());
    // Read once the ten minutes are over, and not before.
    assert_eq!(requests(cx, &host, 25), 0);
    assert_eq!(
        after(cx, &host, 21),
        ["GET /actions/runs", "GET /actions/runs/10/jobs 304"]
    );
}

#[gpui_kit::test]
fn checks_shown_again_wait_for_a_limited_host(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (_view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    host.fail("/check-runs", 1, 429, &[("Retry-After", "300")]);
    assert_eq!(check_reads(&after(cx, &host, 21)), 1);
    // Another screen, and back a minute on: not read at once.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    after(cx, &host, 60);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    assert_eq!(check_reads(&asked(&host.take(), API)), 0);
    // Read once the five minutes are over, and not before.
    assert_eq!(check_reads(&after(cx, &host, 200)), 0);
    assert_eq!(check_reads(&after(cx, &host, 50)), 1);
}

#[gpui_kit::test]
fn a_limited_list_shown_again_waits_for_the_host(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    after(cx, &host, 5);
    host.fail("/pulls", 1, 429, &[("Retry-After", "600")]);
    view.update(cx, crate::hosted::HostedView::reload);
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert!(view.read_with(cx, |view, _| view.list_stale().is_some()));
    // Another screen, and back a minute on: before, the list was read
    // at once, as the host had said not to.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    after(cx, &host, 60);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 0);
    // Read once the ten minutes are over, and not before.
    assert_eq!(list_reads(&after(cx, &host, 500)), 0);
    assert_eq!(list_reads(&after(cx, &host, 50)), 1);
    assert!(view.read_with(cx, |view, _| view.list_stale().is_none()));
}

#[gpui_kit::test]
fn checks_shown_again_are_read_once(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    after(cx, &host, 5);
    // Another pull request and back, while both reads of their checks
    // are slow.
    let slow = (
        host.hold_once("/commits/abc2/check-runs"),
        host.hold_once("/commits/abc1/check-runs"),
    );
    view.update(cx, |view, cx| view.select(2, cx));
    settle(cx);
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    assert_eq!(check_reads(&asked(&host.take(), API)), 1);
    // Before, the first one's wait for its next read went on, and read
    // its checks again while that read was out.
    assert_eq!(check_reads(&after(cx, &host, 21)), 0);
    drop(slow);
    settle(cx);
    assert_eq!(check_reads(&after(cx, &host, 21)), 1);
}

#[gpui_kit::test]
fn runs_first_shown_behind_other_windows_stop_being_read(cx: &mut TestAppContext) {
    let host = runs_host();
    let (_workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    cx.deactivate_window();
    settle(cx);
    // CI Runs is first shown with the window behind others: before, its
    // runs were read for as long as it stayed there.
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    host.take();
    let hour: usize = (0..180)
        .map(|_| {
            after(cx, &host, 20)
                .iter()
                .filter(|asked| *asked == "GET /actions/runs 304")
                .count()
        })
        .sum();
    assert_eq!(hour, 89);
}

#[gpui_kit::test]
fn an_expired_sign_in_is_said_and_signing_in_again_reads(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.items().len(),
                view.error().map(ToString::to_string),
                view.sign_in_expired(),
            )
        })
    };
    assert_eq!(shown(cx), (2, None, false));
    let later = std::time::Instant::now() + Duration::from_secs(61);
    // Back at the window after a while, the host is having trouble: the
    // rows stay as they were, quietly.
    host.fail("/pulls", 1, 502, &[]);
    view.update(cx, |view, cx| view.window_activated_at(later, cx));
    settle(cx);
    assert_eq!(shown(cx), (2, None, false));
    // The sign-in has expired: before, that was as quiet, the rows left
    // as they were with nothing to say why. Now it says so, and offers
    // to sign in again.
    host.fail("/pulls", 1, 401, &[]);
    view.update(cx, |view, cx| {
        view.window_activated_at(later + Duration::from_secs(61), cx);
    });
    settle(cx);
    assert_eq!(
        shown(cx),
        (
            2,
            Some("The sign-in has expired or was revoked. Sign in to github.com again.".to_owned()),
            true
        )
    );
    // Signed in again, the list is read as the view shows again: before,
    // the error stayed until Reload.
    host.recover();
    host.take();
    view.update(cx, crate::hosted::HostedView::activate);
    settle(cx);
    let seen = asked(&host.take(), API);
    assert!(seen.contains(&"GET /pulls".to_owned()), "{seen:?}");
    assert_eq!(shown(cx), (2, None, false));
}

/// CI runs with one going, and the pull requests of [`pulls_host`].
fn both_host() -> std::sync::Arc<Host> {
    let host = runs_host();
    host.set(
        "/repos/ada/engine/pulls?",
        format!(
            "[{},{}]",
            pull(1, "feature", "ada/engine", false),
            pull(2, "other", "ada/engine", false)
        ),
    );
    host.set("/pulls/1", pull(1, "feature", "ada/engine", false));
    host.set("/pulls/2", pull(2, "other", "ada/engine", false));
    host.set(
        "/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"build","status":"in_progress","conclusion":null,"html_url":null}]}"#
            .to_owned(),
    );
    host.set(
        "/repos/ada/engine",
        r#"{"delete_branch_on_merge":false}"#.to_owned(),
    );
    host.set("/graphql", r#"{"data":{}}"#.to_owned());
    host
}

#[gpui_kit::test]
fn a_limit_one_screen_ran_into_holds_the_others_back(cx: &mut TestAppContext) {
    let host = both_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    host.take();
    // CI Runs is told to ask again in ten minutes.
    host.fail("/actions/runs", 1, 429, &[("Retry-After", "600")]);
    assert_eq!(after(cx, &host, 21), ["GET /actions/runs"]);
    // Pull Requests, shown for the first time a minute on, reads its
    // first pull request: its checks, comments, events, reviewers,
    // reviews and merge. Before, all 8 requests went to the host, as it
    // had said not to; now none does, and each part says what CI Runs
    // said.
    after(cx, &host, 60);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    assert_eq!(asked(&host.take(), API), Vec::<String>::new());
    assert_eq!(
        view.read_with(cx, |view, _| view.checks(1).cloned()),
        Some(Checks::Failed(
            "GitHub is rate limiting requests. Try again in 9 minutes.".into()
        ))
    );
    // Reload, a click, isn't sent either: it's answered at once, with
    // the same words. The rows stay under them: before, the error page
    // took their place, while the header still counted them.
    view.update(cx, crate::hosted::HostedView::reload);
    settle(cx);
    assert_eq!(asked(&host.take(), API), Vec::<String>::new());
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.items().len(),
                view.error().map(ToString::to_string),
                view.list_stale().map(str::to_owned),
            )
        })
    };
    assert_eq!(
        shown(cx),
        (
            2,
            None,
            Some("GitHub is rate limiting requests. Try again in 9 minutes.".to_owned())
        )
    );
    // Nor is anything else for those ten minutes: 79 requests, before,
    // most of them this pull request's checks every 20 seconds.
    assert_eq!(requests(cx, &host, 25), 0);
    // Once they're over, the list is read by itself.
    assert_eq!(list_reads(&after(cx, &host, 21)), 1);
    assert_eq!(shown(cx), (2, None, None));
}

#[gpui_kit::test]
fn a_search_limit_does_not_hold_the_list_back(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    after(cx, &host, 5);
    let searches = |seen: &[String]| {
        seen.iter()
            .filter(|asked| asked.contains("/search/issues"))
            .count()
    };
    // GitHub's search quota, 30 a minute, is spent for 40 seconds more.
    let reset = (crate::hosted::watch::epoch_now() + 40).to_string();
    host.fail(
        "/search/issues",
        1,
        403,
        &[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", &reset),
            ("X-RateLimit-Resource", "search"),
        ],
    );
    view.update(cx, |view, cx| view.set_query("crash", cx));
    assert_eq!(searches(&after(cx, &host, 2)), 1);
    // Another search isn't sent while it lasts.
    view.update(cx, |view, cx| view.set_query("crash on start", cx));
    assert_eq!(searches(&after(cx, &host, 2)), 0);
    assert_eq!(
        view.read_with(cx, |view, _| view.search_status().clone()),
        crate::hosted::SearchStatus::Failed(
            "GitHub is rate limiting requests. Try again in a minute.".into()
        )
    );
    // The list and the checks, which count against another quota, are
    // read as ever.
    view.update(cx, |view, cx| view.set_query("", cx));
    view.update(cx, crate::hosted::HostedView::reload);
    settle(cx);
    let seen = asked(&host.take(), API);
    assert_eq!(list_reads(&seen), 1, "{seen:?}");
    assert_eq!(check_reads(&seen), 1, "{seen:?}");
    assert!(view.read_with(cx, |view, _| view.error().is_none()));
    // Once the 40 seconds are over, searches are sent again.
    after(cx, &host, 40);
    view.update(cx, |view, cx| view.set_query("crash", cx));
    assert_eq!(searches(&after(cx, &host, 2)), 1);
}

/// Shows History on the repository's one commit, whose check is
/// running, and returns the diff pane and the commit.
fn show_commit(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    cx: &mut VisualTestContext,
    dir: &tempfile::TempDir,
) -> (
    gpui_kit::Entity<crate::diff_pane::DiffPane>,
    bonsai_git::Oid,
) {
    let head = git(
        &dir.path().canonicalize().unwrap().join("engine"),
        &["rev-parse", "HEAD"],
    );
    let oid = bonsai_git::Oid::new(head);
    cx.dispatch_action(commands::ShowHistory);
    let (history, diff) = workspace.read_with(cx, |w, _| {
        let tab = &w.tabs[w.active];
        (tab.history.clone(), tab.diff.clone())
    });
    history.update(cx, |history, cx| history.reveal(&oid, cx));
    settle(cx);
    (diff, oid)
}

/// How many of `seen` read a commit's checks in `ada/engine`.
fn commit_reads(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| asked.starts_with("GET /commits/") && asked.contains("/check-runs"))
        .count()
}

/// How many times the commit's checks are read in `polls` waits of
/// `seconds`.
fn commit_polls(cx: &mut VisualTestContext, host: &Host, polls: usize, seconds: u64) -> usize {
    (0..polls)
        .map(|_| commit_reads(&after(cx, host, seconds)))
        .sum()
}

#[gpui_kit::test]
fn a_commits_checks_are_read_only_while_history_shows(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    let (_diff, _oid) = show_commit(&workspace, cx, &dir);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    // Its check is running: read again every 20 seconds, two requests
    // the host answers 304.
    after(cx, &host, 21);
    let poll = after(cx, &host, 21);
    assert_eq!(poll.len(), 2, "{poll:?}");
    assert!(poll.iter().all(|asked| asked.ends_with(" 304")), "{poll:?}");
    assert_eq!(commit_polls(cx, &host, 13, 21), 13);
    // On another screen they aren't: 15 reads in five minutes, before,
    // for as long as the commit stayed selected in History.
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    host.take();
    assert_eq!(commit_polls(cx, &host, 15, 21), 0);
    // Shown again, they're read at once, and on.
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
    // Nor behind Welcome.
    cx.dispatch_action(commands::ShowWelcome);
    settle(cx);
    host.take();
    assert_eq!(commit_polls(cx, &host, 15, 21), 0);
    cx.dispatch_action(commands::CloseTab);
    settle(cx);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    // Nor behind another repository's tab.
    open_other(&workspace, cx, &dir);
    host.take();
    assert_eq!(requests(cx, &host, 15), 0);
    cx.dispatch_action(commands::PreviousTab);
    settle(cx);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
}

#[gpui_kit::test]
fn a_commits_checks_stop_being_read_long_behind_other_windows(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    show_commit(&workspace, cx, &dir);
    host.take();
    // Behind other windows they're read on for half an hour, then not
    // at all: 180 reads in an hour, before.
    cx.deactivate_window();
    settle(cx);
    assert_eq!(commit_polls(cx, &host, 180, 20), 89);
    // Back in front, they're read at once, and on.
    cx.update(|window, _| window.activate_window());
    settle(cx);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
}

#[gpui_kit::test]
fn a_failed_read_keeps_a_commits_checks_and_the_watch(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    let (diff, oid) = show_commit(&workspace, cx, &dir);
    host.take();
    let shown = |cx: &mut VisualTestContext| {
        diff.read_with(cx, |diff, _| {
            (
                matches!(diff.commit_checks(&oid), Some(Checks::Loaded(checks)) if checks.len() == 1),
                diff.commit_checks_unread(&oid).map(str::to_owned),
            )
        })
    };
    assert_eq!(shown(cx), (true, None));
    // One read fails. Before, the checks went from the commit, and were
    // never read again.
    host.fail_once("/check-runs");
    assert_eq!(commit_polls(cx, &host, 1, 21), 1);
    assert_eq!(
        shown(cx),
        (true, Some("github.com answered with HTTP 500.".to_owned()))
    );
    // Read again after twice the wait, then as before.
    assert_eq!(commit_polls(cx, &host, 1, 21), 0);
    assert_eq!(commit_polls(cx, &host, 1, 20), 1);
    assert_eq!(shown(cx), (true, None));
    assert_eq!(commit_polls(cx, &host, 1, 21), 1);
    // Offline for half an hour: 9 reads, where every 20 seconds is 90.
    host.fail("/check-runs", usize::MAX, 0, &[]);
    assert_eq!(commit_polls(cx, &host, 86, 21), 9);
    assert!(shown(cx).1.unwrap().starts_with("Could not reach"));
    host.recover();
    assert!(commit_polls(cx, &host, 15, 21) > 0);
    assert_eq!(shown(cx), (true, None));
    // A host that limits requests is asked again when it says: nothing
    // for five minutes, 14 reads before.
    host.fail("/check-runs", 1, 429, &[("Retry-After", "300")]);
    assert_eq!(commit_polls(cx, &host, 1, 21), 1);
    assert_eq!(requests(cx, &host, 14), 0);
    assert_eq!(commit_polls(cx, &host, 1, 21), 1);
    assert_eq!(shown(cx), (true, None));
    // A sign-in that expired isn't asked about again.
    host.fail("/check-runs", 1, 401, &[]);
    assert_eq!(commit_polls(cx, &host, 1, 21), 1);
    assert_eq!(commit_polls(cx, &host, 15, 21), 0);
    assert!(shown(cx).0);
}

#[gpui_kit::test]
fn a_commits_checks_that_could_not_be_read_are_read_again(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    // The first read fails, so there's nothing to show. Before, that was
    // the end: no checks on the commit until another was selected and
    // this one again.
    host.fail_once("/check-runs");
    let (diff, oid) = show_commit(&workspace, cx, &dir);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    assert!(diff.read_with(cx, |diff, _| matches!(
        diff.commit_checks(&oid),
        Some(Checks::Failed(_))
    )));
    // Read again after 40 seconds, and then on as its check runs.
    assert_eq!(commit_polls(cx, &host, 1, 21), 0);
    assert_eq!(commit_polls(cx, &host, 1, 20), 1);
    assert!(diff.read_with(cx, |diff, _| matches!(
        diff.commit_checks(&oid),
        Some(Checks::Loaded(_))
    )));
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
}

/// A failed check GitHub Actions can start again, `and` the checks
/// before it.
fn failed_check(and: &str) -> String {
    format!(
        r#"{{"total_count":1,"check_runs":[{and}{{"name":"macos","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/77/job/5"}}]}}"#
    )
}

#[gpui_kit::test]
fn finished_checks_that_could_not_be_read_again_are_read_again(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.set("/check-runs", failed_check(""));
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    let (diff, oid) = show_commit(&workspace, cx, &dir);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    let unread = |cx: &mut VisualTestContext| {
        diff.read_with(cx, |diff, _| {
            diff.commit_checks_unread(&oid).map(str::to_owned)
        })
    };
    // Every check is done: nothing is read again.
    assert_eq!(commit_polls(cx, &host, 3, 21), 0);
    // Started again, and the read after that fails. Before, nothing read
    // them again, as none was running, and "Not updated" stayed for good.
    diff.update(cx, |diff, cx| diff.rerun_failed_checks(&oid, cx));
    settle(cx);
    host.take();
    host.fail("/check-runs", 1, 502, &[]);
    assert_eq!(commit_reads(&after(cx, &host, 4)), 1);
    assert_eq!(
        unread(cx).as_deref(),
        Some("github.com answered with HTTP 502.")
    );
    // Read again after twice the wait, and the strip goes; then the
    // three reads that follow checks started again, as the host lists
    // none as running, and nothing more.
    assert_eq!(commit_polls(cx, &host, 1, 21), 0);
    assert_eq!(commit_polls(cx, &host, 1, 20), 1);
    assert_eq!(unread(cx), None);
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
    assert_eq!(commit_polls(cx, &host, 15, 21), 0);
}

#[gpui_kit::test]
fn checks_started_again_during_a_read_are_read_after_it(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.set(
        "/check-runs",
        failed_check(
            r#"{"name":"build","status":"in_progress","conclusion":null,"html_url":null},"#,
        ),
    );
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    let (diff, oid) = show_commit(&workspace, cx, &dir);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    // Started again a second before the next read, which is slow to come
    // back: the read for the rerun is due while it's out.
    after(cx, &host, 19);
    diff.update(cx, |diff, cx| diff.rerun_failed_checks(&oid, cx));
    settle(cx);
    host.take();
    let slow = host.hold_once("/check-runs");
    assert_eq!(commit_reads(&after(cx, &host, 1)), 1);
    assert_eq!(commit_reads(&after(cx, &host, 3)), 0);
    // Once it's in, the checks are read again at once. Before, that read
    // was dropped, and they waited for the next one.
    slow.send(()).unwrap();
    settle(cx);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    // And on, every 20 seconds, as one still runs.
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
}

#[gpui_kit::test]
fn a_commits_checks_started_again_are_followed_until_they_run(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.set("/check-runs", failed_check(""));
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    let (diff, oid) = show_commit(&workspace, cx, &dir);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    diff.update(cx, |diff, cx| diff.rerun_failed_checks(&oid, cx));
    settle(cx);
    host.take();
    // Three seconds on the host still lists the check as failed: it
    // hasn't queued it yet.
    assert_eq!(commit_reads(&after(cx, &host, 4)), 1);
    // Before, that was the last read, as none was running: the check
    // showed as failed while it ran, until another commit was selected
    // and this one again. Now it's read 6 and 12 seconds on,
    assert_eq!(commit_reads(&after(cx, &host, 7)), 1);
    host.set(
        "/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"macos","status":"in_progress","conclusion":null,"html_url":"https://github.com/ada/engine/actions/runs/77/job/6"}]}"#.to_owned(),
    );
    assert_eq!(commit_reads(&after(cx, &host, 13)), 1);
    assert!(diff.read_with(cx, |diff, _| matches!(
        diff.commit_checks(&oid),
        Some(Checks::Loaded(checks)) if checks[0].state == bonsai_providers::CheckState::Pending
    )));
    // and then every 20 seconds, as any running check is.
    assert_eq!(commit_polls(cx, &host, 3, 21), 3);
}

#[gpui_kit::test]
fn a_commits_checks_that_never_start_again_are_not_read_for_good(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.set("/check-runs", failed_check(""));
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    let (diff, oid) = show_commit(&workspace, cx, &dir);
    assert_eq!(commit_reads(&asked(&host.take(), API)), 1);
    diff.update(cx, |diff, cx| diff.rerun_failed_checks(&oid, cx));
    settle(cx);
    host.take();
    // Read 3 seconds on, then 6, 12 and 24 seconds after that, and no
    // more.
    assert_eq!(commit_polls(cx, &host, 46, 1), 4);
    assert_eq!(commit_polls(cx, &host, 15, 21), 0);
    // Started again later, they are followed anew.
    diff.update(cx, |diff, cx| diff.rerun_failed_checks(&oid, cx));
    settle(cx);
    host.take();
    assert_eq!(commit_polls(cx, &host, 46, 1), 4);
}

/// How many of `seen` ask GitHub's GraphQL about a pull request's merge.
fn merge_asks(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| *asked == "POST https://api.github.com/graphql")
        .count()
}

#[gpui_kit::test]
fn a_pull_requests_merge_is_asked_about_when_its_checks_change(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    after(cx, &host, 5);
    // An hour of a running check: 180 reads of it, every 20 seconds.
    // Before, each came with a GraphQL query about the merge, which
    // GitHub never answers "not modified" and counts a point each: 180.
    // Now it's asked every five minutes while nothing changes: 12.
    let mut reads = 0;
    let mut asks = 0;
    for _ in 0..180 {
        let seen = after(cx, &host, 20);
        reads += check_reads(&seen);
        asks += merge_asks(&seen);
    }
    assert_eq!((reads, asks), (180, 12));
    // The check passes: the merge is asked about with that read, since
    // it may be free to go ahead now.
    host.set(
        "/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"build","status":"completed","conclusion":"success","html_url":null}]}"#
            .to_owned(),
    );
    let seen = after(cx, &host, 21);
    assert_eq!((check_reads(&seen), merge_asks(&seen)), (1, 1), "{seen:?}");
    assert!(view.read_with(
        cx,
        |view, _| matches!(view.checks(1), Some(Checks::Loaded(checks)) if checks[0].state == bonsai_providers::CheckState::Success)
    ));
    // Nothing runs: nothing more is read.
    assert_eq!(requests(cx, &host, 15), 0);
}

/// Opens Pull Requests on [`REMOTE`] with `host` answering, its first
/// ask about the first pull request's merge failing.
fn open_list_failing_its_merge_ask<'a>(
    cx: &'a mut TestAppContext,
    host: &std::sync::Arc<Host>,
) -> (
    gpui_kit::Entity<crate::hosted::HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, host);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    host.take();
    host.fail("/graphql", 1, 502, &[]);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    let seen = asked(&host.take(), API);
    assert_eq!(merge_asks(&seen), 1, "{seen:?}");
    (view, cx, dir)
}

#[gpui_kit::test]
fn a_merge_ask_that_failed_is_asked_with_the_next_checks(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (_view, cx, _dir) = open_list_failing_its_merge_ask(cx, &host);
    // Its check runs: the next read asks about the merge again. Before,
    // the failed ask counted, and the next was five minutes on.
    let seen = after(cx, &host, 21);
    assert_eq!((check_reads(&seen), merge_asks(&seen)), (1, 1), "{seen:?}");
    // Then every five minutes, as ever.
    let asks: usize = (0..13).map(|_| merge_asks(&after(cx, &host, 21))).sum();
    assert_eq!(asks, 0);
}

#[gpui_kit::test]
fn a_merge_ask_that_failed_with_its_checks_done_is_asked_again(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.set(
        "/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"build","status":"completed","conclusion":"success","html_url":null}]}"#
            .to_owned(),
    );
    let (_view, cx, _dir) = open_list_failing_its_merge_ask(cx, &host);
    // No read of the checks will ask again: it's asked once more by
    // itself after twice their wait. Before, the merge box stayed as the
    // failed ask left it.
    assert_eq!(merge_asks(&after(cx, &host, 39)), 0);
    assert_eq!(merge_asks(&after(cx, &host, 2)), 1);
    // Once is all.
    assert_eq!(requests(cx, &host, 30), 0);
}

#[gpui_kit::test]
fn a_merge_ask_that_failed_again_is_not_asked_on_and_on(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.set(
        "/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"build","status":"completed","conclusion":"success","html_url":null}]}"#
            .to_owned(),
    );
    let (_view, cx, _dir) = open_list_failing_its_merge_ask(cx, &host);
    host.fail("/graphql", 1, 502, &[]);
    assert_eq!(merge_asks(&after(cx, &host, 41)), 1);
    assert_eq!(requests(cx, &host, 30), 0);
}

#[gpui_kit::test]
fn a_list_that_could_not_be_read_again_says_so_and_is_read_again(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    after(cx, &host, 5);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.items().len(),
                view.error().map(ToString::to_string),
                view.list_stale().map(str::to_owned),
            )
        })
    };
    let later = std::time::Instant::now() + Duration::from_secs(61);
    // Back at the window after a while, the host is having trouble.
    // Before, the rows stayed with nothing to say they were old, until
    // the window was left and come back to again.
    host.fail("/pulls", 1, 502, &[]);
    view.update(cx, |view, cx| view.window_activated_at(later, cx));
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        shown(cx),
        (
            2,
            None,
            Some("github.com answered with HTTP 502.".to_owned())
        )
    );
    // Read again after 40 seconds, and the line goes.
    assert_eq!(list_reads(&after(cx, &host, 39)), 0);
    assert_eq!(list_reads(&after(cx, &host, 2)), 1);
    assert_eq!(shown(cx), (2, None, None));
    assert_eq!(list_reads(&after(cx, &host, 600)), 0);
    // Offline for half an hour: 9 reads, the rows kept throughout.
    host.fail("/pulls", usize::MAX, 0, &[]);
    view.update(cx, |view, cx| {
        view.window_activated_at(later + Duration::from_secs(700), cx);
    });
    settle(cx);
    let mut reads = list_reads(&asked(&host.take(), API));
    for _ in 0..86 {
        reads += list_reads(&after(cx, &host, 21));
    }
    assert_eq!(reads, 9);
    assert_eq!(shown(cx).0, 2);
    assert!(shown(cx).2.unwrap().starts_with("Could not reach"));
    // On another screen it isn't read; shown again, once what's left of
    // the wait is over.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    host.recover();
    assert_eq!(list_reads(&after(cx, &host, 200)), 0);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 0);
    assert_eq!(list_reads(&after(cx, &host, 301)), 1);
    assert_eq!(shown(cx), (2, None, None));
    // A host that limits requests is asked again when it says.
    host.fail("/pulls", 1, 429, &[("Retry-After", "600")]);
    view.update(cx, |view, cx| {
        view.window_activated_at(later + Duration::from_secs(4_000), cx);
    });
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        shown(cx).2.as_deref(),
        Some("GitHub is rate limiting requests. Try again in 10 minutes.")
    );
    assert_eq!(requests(cx, &host, 28), 0);
    assert_eq!(list_reads(&after(cx, &host, 21)), 1);
    assert_eq!(shown(cx), (2, None, None));
    // Something reading again can't mend (the repository is gone) is
    // said, and not asked about again until the view is shown again.
    host.fail("/pulls", 1, 404, &[]);
    view.update(cx, |view, cx| {
        view.window_activated_at(later + Duration::from_secs(8_000), cx);
    });
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        shown(cx),
        (
            2,
            None,
            Some("Not found, or this account can't see it.".to_owned())
        )
    );
    assert_eq!(list_reads(&after(cx, &host, 900)), 0);
    view.update(cx, crate::hosted::HostedView::activate);
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert_eq!(shown(cx), (2, None, None));
}

#[gpui_kit::test]
fn a_reload_that_fails_keeps_the_rows_but_not_an_expired_sign_in(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    after(cx, &host, 5);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.items().len(),
                view.error().map(ToString::to_string),
                view.list_stale().map(str::to_owned),
            )
        })
    };
    // The host is down: the rows stay, under why they weren't updated.
    // Before, the error page took their place.
    host.fail("/pulls", 1, 502, &[]);
    view.update(cx, crate::hosted::HostedView::reload);
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        shown(cx),
        (
            2,
            None,
            Some("github.com answered with HTTP 502.".to_owned())
        )
    );
    // Read again by itself after 40 seconds, and the line goes.
    assert_eq!(list_reads(&after(cx, &host, 41)), 1);
    assert_eq!(shown(cx), (2, None, None));
    // A sign-in that expired is said in their place, with Sign In Again.
    host.fail("/pulls", 1, 401, &[]);
    view.update(cx, crate::hosted::HostedView::reload);
    settle(cx);
    assert!(shown(cx).1.is_some());
    assert!(view.read_with(cx, |view, _| view.sign_in_expired()));
}

#[gpui_kit::test]
fn a_list_read_again_by_itself_keeps_its_error_until_the_answer(cx: &mut TestAppContext) {
    let host = pulls_host();
    host.link(
        "/pulls?state=open",
        format!("<{API}/pulls/page2>; rel=\"next\""),
    );
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    after(cx, &host, 5);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.items().len(),
                view.error().map(ToString::to_string),
                view.list_stale().map(str::to_owned),
            )
        })
    };
    // The next page fails: the error is said, rows and all.
    host.fail("/pulls/page2", 1, 502, &[]);
    view.update(cx, crate::hosted::HostedView::load_more);
    settle(cx);
    host.take();
    let failed = Some("github.com answered with HTTP 502.".to_owned());
    assert_eq!(shown(cx), (2, failed.clone(), None));
    // Read again by itself, slowly: the error stays while it's out.
    // Before, it went at once, the rows showed, and back it came.
    let slow = host.hold_once("/pulls");
    assert_eq!(list_reads(&after(cx, &host, 41)), 1);
    assert_eq!(shown(cx), (2, failed, None));
    slow.send(()).unwrap();
    settle(cx);
    assert_eq!(shown(cx), (2, None, None));
}

#[gpui_kit::test]
fn a_list_read_again_during_a_later_page_is_still_read_again(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    after(cx, &host, 5);
    let stale = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.list_stale().map(str::to_owned))
    };
    // Back at the window, the list can't be read again: it's to be read
    // again in 40 seconds.
    host.fail("/pulls", 1, 502, &[]);
    let later = std::time::Instant::now() + Duration::from_secs(61);
    view.update(cx, |view, cx| view.window_activated_at(later, cx));
    settle(cx);
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert!(stale(cx).is_some());
    // A next page is asked for, and is slow: still out as the 40
    // seconds are over.
    after(cx, &host, 30);
    let slow = host.hold_once("/pulls/page2");
    view.update(cx, |view, cx| {
        view.set_next_page(format!("{API}/pulls/page2"));
        view.load_more(cx);
    });
    assert_eq!(list_reads(&after(cx, &host, 11)), 0);
    slow.send(()).unwrap();
    settle(cx);
    host.take();
    // The list is still read again, and the line goes. Before, the wait
    // was dropped as the page was out, and the line stayed for good.
    let reads: usize = (0..4).map(|_| list_reads(&after(cx, &host, 21))).sum();
    assert_eq!(reads, 1);
    assert_eq!(stale(cx), None);
}

#[gpui_kit::test]
fn a_list_that_could_not_be_read_at_first_is_read_again(cx: &mut TestAppContext) {
    let host = pulls_host();
    let (view, cx, _dir, _) = open_list(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    after(cx, &host, 5);
    // The closed ones are asked for, and the host is down: there's
    // nothing to show.
    host.fail("/pulls", usize::MAX, 503, &[]);
    view.update(cx, |view, cx| {
        view.set_filter(bonsai_providers::StateFilter::Closed, cx);
    });
    settle(cx);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (view.items().len(), view.error().map(ToString::to_string))
        })
    };
    assert_eq!(list_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        shown(cx),
        (0, Some("github.com answered with HTTP 503.".to_owned()))
    );
    // Before, that page stayed until Reload. Now the list is read again
    // after 40 seconds, 80, 160, then every five minutes.
    let reads: Vec<usize> = [41, 80, 160, 300, 300]
        .into_iter()
        .map(|wait| list_reads(&after(cx, &host, wait)))
        .collect();
    assert_eq!(reads, [1, 1, 1, 1, 1]);
    assert_eq!(shown(cx).0, 0);
    // The host is back: the next read fills the list.
    host.recover();
    assert_eq!(list_reads(&after(cx, &host, 300)), 1);
    assert_eq!(shown(cx), (2, None));
    assert_eq!(list_reads(&after(cx, &host, 900)), 0);
}

/// One release of `ada/engine`, as GitHub lists it.
fn release(id: u64, tag: &str) -> String {
    format!(
        r#"{{"id":{id},"tag_name":"{tag}","name":"Engine {tag}","body":"Faster","draft":false,"prerelease":false,"published_at":"2026-12-01T10:00:00Z","author":{{"login":"ada"}},"html_url":"https://github.com/ada/engine/releases/tag/{tag}","assets":[]}}"#
    )
}

/// How many of `seen` read the runs.
fn runs_reads(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| *asked == "GET /actions/runs" || *asked == "GET /actions/runs 304")
        .count()
}

/// How many of `seen` read the releases.
fn release_reads(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| asked.starts_with("GET /releases"))
        .count()
}

/// Leaves the window for `seconds` and comes back; returns what was
/// asked for as it came back.
fn away(cx: &mut VisualTestContext, host: &Host, seconds: u64) -> Vec<String> {
    cx.deactivate_window();
    settle(cx);
    after(cx, host, seconds);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    asked(&host.take(), API)
}

#[gpui_kit::test]
fn back_at_the_window_reads_the_runs_again(cx: &mut TestAppContext) {
    let host = runs_host();
    // No run is going, so nothing reads them every 20 seconds.
    let done = |runs: &[String]| format!(r#"{{"workflow_runs":[{}]}}"#, runs.join(","));
    host.set(
        "/actions/runs?",
        done(&[run(9, "completed", r#""success""#)]),
    );
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    assert_eq!(requests(cx, &host, 3), 0);
    // A push starts a run while Bonsai is behind the editor. Before, it
    // didn't show on coming back: 0 reads, until CI Runs was chosen
    // again. Now the runs are read once the last read is a minute old,
    // as the pull requests are.
    host.set(
        "/actions/runs?",
        done(&[
            run(11, "in_progress", "null"),
            run(9, "completed", r#""success""#),
        ]),
    );
    assert_eq!(runs_reads(&away(cx, &host, 30)), 1);
    assert_eq!(view.read_with(cx, |view, _| view.runs().len()), 2);
    // It's going: read every 20 seconds from here, so coming back reads
    // nothing more.
    assert_eq!(runs_reads(&after(cx, &host, 21)), 1);
    assert_eq!(runs_reads(&away(cx, &host, 10)), 0);
    // Back within a minute of the last read: not read again.
    host.set(
        "/actions/runs?",
        done(&[
            run(11, "completed", r#""success""#),
            run(9, "completed", r#""success""#),
        ]),
    );
    assert_eq!(runs_reads(&after(cx, &host, 21)), 1);
    assert_eq!(runs_reads(&away(cx, &host, 30)), 0);
    assert_eq!(runs_reads(&away(cx, &host, 40)), 1);
    // Not while another screen shows.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    host.take();
    assert_eq!(runs_reads(&away(cx, &host, 90)), 0);
}

#[gpui_kit::test]
fn back_at_the_window_reads_the_releases_again(cx: &mut TestAppContext) {
    let host = runs_host();
    host.set("/releases?", format!("[{}]", release(71, "v1.2.0")));
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
    assert_eq!(release_reads(&asked(&host.take(), API)), 1);
    // A release is published while Bonsai is behind the browser. Before,
    // it didn't show on coming back: 0 reads, until Releases was chosen
    // again.
    host.set(
        "/releases?",
        format!("[{},{}]", release(72, "v1.3.0"), release(71, "v1.2.0")),
    );
    assert_eq!(release_reads(&away(cx, &host, 30)), 0);
    assert_eq!(release_reads(&away(cx, &host, 40)), 1);
    assert_eq!(view.read_with(cx, |view, _| view.releases().len()), 2);
    // Nothing reads them otherwise.
    assert_eq!(requests(cx, &host, 15), 0);
    // Back when the host is down: the releases stay, under a line that
    // says they weren't updated. A failure page in their place, before.
    host.fail("/releases", 1, 502, &[]);
    assert_eq!(release_reads(&away(cx, &host, 61)), 1);
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.releases().len(),
            view.unavailable().map(str::to_owned),
            view.stale().map(str::to_owned)
        )),
        (
            2,
            None,
            Some("github.com answered with HTTP 502.".to_owned())
        )
    );
    // Read again after 40 seconds, and the line goes.
    assert_eq!(release_reads(&after(cx, &host, 39)), 0);
    assert_eq!(release_reads(&after(cx, &host, 2)), 1);
    assert!(view.read_with(cx, |view, _| view.stale().is_none()));
    // Not while another screen shows.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    host.take();
    assert_eq!(release_reads(&away(cx, &host, 90)), 0);
}

#[gpui_kit::test]
fn runs_and_releases_that_could_not_be_read_at_first_are_read_again(cx: &mut TestAppContext) {
    let host = runs_host();
    host.set("/releases?", format!("[{}]", release(71, "v1.2.0")));
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    // The host is down as CI Runs first shows: there's nothing to show.
    host.fail("/actions/runs", usize::MAX, 503, &[]);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let runs = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    assert_eq!(runs_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        runs.read_with(cx, |view, _| view.unavailable().map(str::to_owned)),
        Some("github.com answered with HTTP 503.".to_owned())
    );
    // Before, "Bonsai could not read CI runs" stayed until the section
    // was chosen again. Now they're read again after 40 seconds, 80,
    // 160, then every five minutes.
    let reads: Vec<usize> = [41, 80, 160, 300]
        .into_iter()
        .map(|wait| runs_reads(&after(cx, &host, wait)))
        .collect();
    assert_eq!(reads, [1, 1, 1, 1]);
    // Not on another screen; shown again, once what's left of the wait
    // is over.
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    assert_eq!(runs_reads(&after(cx, &host, 200)), 0);
    host.recover();
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    assert_eq!(runs_reads(&asked(&host.take(), API)), 0);
    assert_eq!(runs_reads(&after(cx, &host, 101)), 1);
    assert_eq!(
        runs.read_with(cx, |view, _| (
            view.runs().len(),
            view.unavailable().is_none()
        )),
        (3, true)
    );
    // Releases the same: a limited host is asked again when it says.
    host.fail("/releases", 1, 429, &[("Retry-After", "120")]);
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    let releases = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
    assert_eq!(release_reads(&asked(&host.take(), API)), 1);
    assert_eq!(
        releases.read_with(cx, |view, _| view.unavailable().map(str::to_owned)),
        Some("GitHub is rate limiting requests. Try again in 2 minutes.".to_owned())
    );
    assert_eq!(requests(cx, &host, 5), 0);
    assert_eq!(release_reads(&after(cx, &host, 21)), 1);
    assert_eq!(
        releases.read_with(cx, |view, _| (
            view.releases().len(),
            view.unavailable().is_none()
        )),
        (1, true)
    );
    // Read, they aren't read again until the window is come back to.
    assert_eq!(requests(cx, &host, 15), 0);
}
