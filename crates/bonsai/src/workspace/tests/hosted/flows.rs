//! The hosted flows end to end, against a fake GitHub: what a key or an
//! action sends, and what shows once the host has answered.

use bonsai_providers::LineTarget;
use gpui_kit::{TestAppContext, VisualTestContext};

use super::open_requests::{Host, asked, open_repository, settle};
use super::{Section, pull};
use crate::{
    commands,
    hosted::{DetailSection, HostedView},
};

const REMOTE: &str = "https://github.com/ada/engine.git";
const API: &str = "https://api.github.com/repos/ada/engine";

/// ⌘Enter on a Mac, Ctrl+Enter elsewhere.
const SEND: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};

/// Two open pull requests; the first changes one line of one file.
fn host() -> std::sync::Arc<Host> {
    let host = Host::new(vec![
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
            "/pulls/1/files",
            r#"[{"filename":"src/short.rs","status":"modified","additions":1,"deletions":1,"patch":"@@ -1 +1 @@\n-a\n+b"}]"#
                .to_owned(),
        ),
        (
            "/check-runs",
            r#"{"total_count":0,"check_runs":[]}"#.to_owned(),
        ),
        (
            "/repos/ada/engine",
            r#"{"delete_branch_on_merge":false}"#.to_owned(),
        ),
        ("/graphql", r#"{"data":{}}"#.to_owned()),
    ]);
    host.answer_writes(
        "/issues/1/comments",
        r#"{"id":7,"user":{"login":"ada"},"body":"Looks good","created_at":"2026-11-12T10:00:00Z"}"#
            .to_owned(),
    );
    host.answer_writes(
        "/pulls/1/comments",
        r#"{"id":9,"path":"src/short.rs","line":1,"side":"RIGHT","user":{"login":"ada"},"body":"Why b?","created_at":"2026-11-12T10:00:00Z"}"#
            .to_owned(),
    );
    host
}

/// Pull Requests of [`REMOTE`], its list in, with the workspace it is in.
fn open<'a>(
    cx: &'a mut TestAppContext,
    host: &std::sync::Arc<Host>,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
    gpui_kit::Entity<HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    host.take();
    (workspace, view, cx, dir)
}

/// What was asked since the last look, once everything started is done.
fn seen(cx: &mut VisualTestContext, host: &Host) -> Vec<String> {
    settle(cx);
    asked(&host.take(), API)
}

#[gpui_kit::test]
fn the_send_key_sends_the_comment_being_written(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, _dir) = open(cx, &host);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_input("Looks good");
    settle(cx);
    host.take();
    // Before, the key was the app's Commit: it left for Changes with the
    // comment unsent.
    cx.simulate_keystrokes(SEND);
    assert_eq!(seen(cx, &host), ["POST /issues/1/comments"]);
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::PullRequests
    );
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
    assert!(view.read_with(cx, |view, _| matches!(
        view.conversation(1),
        Some(crate::hosted::Conversation::Loaded(comments)) if comments.len() == 1
    )));
    // With nothing written it sends nothing, and still doesn't commit.
    cx.simulate_keystrokes(SEND);
    assert_eq!(seen(cx, &host), Vec::<String>::new());
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::PullRequests
    );
}

#[gpui_kit::test]
fn the_send_key_sends_a_line_comment_and_escape_closes_an_empty_box(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, _dir) = open(cx, &host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let target = LineTarget {
        path: "src/short.rs".to_owned(),
        old_path: None,
        old_line: None,
        new_line: Some(1),
        start: None,
    };
    let composer = view.read_with(cx, |view, _| view.line_composer().cloned().unwrap());
    let open_box = |cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.set_line_target(Some(target.clone()), cx);
        });
        cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
        settle(cx);
    };
    open_box(cx);
    // Escape closes the box while it is empty.
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.target_lines_text().is_none()));
    assert!(!view.read_with(cx, |view, _| view.has_line_box()));

    open_box(cx);
    cx.simulate_input("Why b?");
    settle(cx);
    // Not with words in it.
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.has_line_box()));
    host.take();
    cx.simulate_keystrokes(SEND);
    assert_eq!(seen(cx, &host), ["POST /pulls/1/comments"]);
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::PullRequests
    );
    assert!(!view.read_with(cx, |view, _| view.has_line_box()));
    assert_eq!(view.read_with(cx, |view, _| view.line_comments(1).len()), 1);
}

/// A repository on the branch `feature/new`, pushed to a remote that
/// stands in for [`REMOTE`], with `host` answering as the app sends
/// requests; Pull Requests shows.
fn open_on_a_pushed_branch<'a>(
    cx: &'a mut TestAppContext,
    host: &std::sync::Arc<Host>,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
    gpui_kit::Entity<HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    use bonsai_git::{Git, Repository};
    use bonsai_keychain::{MemoryStore, TokenStore};
    use bonsai_providers::{ConditionalClient, HttpClient, RateGate};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let upstream = root.join("upstream.git");
    std::fs::create_dir(&upstream).unwrap();
    super::git(&upstream, &["init", "-q", "--bare", "-b", "main"]);
    let local = root.join("engine");
    Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
    super::git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
    super::git(&local, &["remote", "add", "origin", REMOTE]);
    super::git(
        &local,
        &[
            "config",
            &format!("url.{}.insteadOf", upstream.display()),
            REMOTE,
        ],
    );
    super::git(&local, &["push", "-q", "-u", "origin", "main"]);
    super::git(&local, &["switch", "-q", "-c", "feature/new"]);
    super::git(
        &local,
        &["commit", "-q", "--allow-empty", "-m", "New thing"],
    );
    super::git(&local, &["push", "-q", "-u", "origin", "feature/new"]);
    let store: std::sync::Arc<dyn TokenStore> = std::sync::Arc::new(MemoryStore::default());
    super::ada(&root, &store);
    let (workspace, cx) = super::setup(cx, crate::session::Session::default(), None);
    let clock = cx.executor();
    let client: std::sync::Arc<dyn HttpClient> = std::sync::Arc::new(RateGate::with_clock(
        ConditionalClient::new(host.clone()),
        move || clock.now(),
    ));
    workspace.update(cx, |workspace, cx| {
        workspace.set_hosted_env(
            crate::hosted::HostedEnv {
                accounts_path: crate::accounts::accounts_path(&root),
                store,
                client,
            },
            cx,
        );
        workspace.open_path(&local, true, cx).unwrap();
    });
    settle(cx);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    host.take();
    (workspace, view, cx, dir)
}

#[gpui_kit::test]
fn a_pull_request_opened_here_shows_under_the_filter_chosen(cx: &mut TestAppContext) {
    use bonsai_providers::StateFilter;

    let host = host();
    let created = pull(8, "feature/new", "ada/engine", false);
    host.answer_writes("/repos/ada/engine/pulls", created.clone());
    let (workspace, view, cx, _dir) = open_on_a_pushed_branch(cx, &host);
    let badge = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |w, cx| {
            w.tabs[w.active]
                .branch_pull
                .read(cx)
                .badge("feature/new")
                .map(|badge| badge.number)
        })
    };
    assert_eq!(badge(cx), None);
    cx.dispatch_action(commands::CreatePullRequest);
    settle(cx);
    let sheet = workspace
        .read_with(cx, |w, _| w.create_pull_sheet().cloned())
        .expect("the sheet opens");
    // The host lists it from the moment it's open.
    host.set(
        "/repos/ada/engine/pulls?",
        format!(
            "[{created},{},{}]",
            pull(1, "feature", "ada/engine", false),
            pull(2, "other", "ada/engine", false)
        ),
    );
    host.set("/pulls/8", created);
    sheet.update(cx, |sheet, cx| {
        assert!(sheet.can_submit(cx));
        sheet.submit(cx);
    });
    settle(cx);
    sheet.read_with(cx, |sheet, _| assert_eq!(sheet.error(), None));
    // It is selected and listed first, with the others, still under
    // Open: before, the filter went to All to find it.
    view.read_with(cx, |view, _| {
        assert_eq!(view.filter(), StateFilter::Open);
        assert_eq!(view.selected().map(|item| item.number), Some(8));
        assert_eq!(
            view.shown()
                .iter()
                .map(|item| item.number)
                .collect::<Vec<_>>(),
            [8, 1, 2]
        );
    });
    // The branch's badge shows it without waiting for a fetch.
    assert_eq!(badge(cx), Some(8));
}

#[gpui_kit::test]
fn something_opened_under_closed_shows_under_open(cx: &mut TestAppContext) {
    use bonsai_providers::StateFilter;

    let host = host();
    let (_workspace, view, cx, _dir) = open(cx, &host);
    view.update(cx, |view, cx| view.set_filter(StateFilter::Closed, cx));
    settle(cx);
    let created = view.read_with(cx, |view, _| {
        let mut one = view.selected().cloned().unwrap();
        one.number = 8;
        one.title = "New thing".to_owned();
        one
    });
    view.update(cx, |view, cx| view.show_created(created, cx));
    // Listed at once, before the host answers.
    view.read_with(cx, |view, _| {
        assert_eq!(view.filter(), StateFilter::Open);
        assert_eq!(view.selected().map(|item| item.number), Some(8));
    });
    settle(cx);
    // The host's list doesn't hold it yet: it stays, with what is open.
    view.read_with(cx, |view, _| {
        assert_eq!(view.filter(), StateFilter::Open);
        assert_eq!(view.selected().map(|item| item.number), Some(8));
        let mut shown: Vec<u64> = view.shown().iter().map(|item| item.number).collect();
        shown.sort_unstable();
        assert_eq!(shown, [1, 2, 8]);
    });
}

/// What was asked of the REST API since the last look (the GraphQL ask
/// about the merge, which follows by its own clock, left out).
fn read_again(cx: &mut VisualTestContext, host: &Host) -> Vec<String> {
    seen(cx, host)
        .into_iter()
        .filter(|asked| asked.starts_with("GET "))
        .collect()
}

#[gpui_kit::test]
fn what_is_done_to_a_pull_request_here_shows_without_a_reload(cx: &mut TestAppContext) {
    use bonsai_providers::{ItemState, ReviewState, Verdict};

    let host = host();
    let (_workspace, view, cx, _dir) = open(cx, &host);
    let reviews = |cx: &mut VisualTestContext| -> Vec<(String, ReviewState)> {
        view.read_with(cx, |view, _| {
            let item = view.selected().cloned().unwrap();
            view.shown_reviewers(&item)
                .into_iter()
                .map(|status| (status.reviewer.name().to_owned(), status.state))
                .collect()
        })
    };
    assert_eq!(reviews(cx), []);

    // Approve: the host has the review from then on. The reviewers' row
    // is read again and says so; before, only Reload did.
    host.set(
        "/pulls/1/reviews",
        r#"[{"id":5,"user":{"login":"ada"},"state":"APPROVED","submitted_at":"2026-11-12T10:00:00Z"}]"#
            .to_owned(),
    );
    view.update_in(cx, |view, window, cx| {
        view.review(Verdict::Approve, window, cx);
    });
    assert_eq!(
        read_again(cx, &host),
        [
            "GET /issues/1/events 304",
            "GET /pulls/1/requested_reviewers 304",
            "GET /pulls/1/reviews"
        ]
    );
    assert_eq!(reviews(cx), [("ada".to_owned(), ReviewState::Approved)]);

    // Close: the timeline says who closed it, and the branches' badges,
    // which list the open pull requests, are read again.
    host.set(
        "/issues/1/events",
        r#"[{"event":"closed","actor":{"login":"ada"},"created_at":"2026-11-12T11:00:00Z"}]"#
            .to_owned(),
    );
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 0);
    view.update(cx, HostedView::toggle_open);
    let asked = read_again(cx, &host);
    assert!(
        asked.contains(&"GET /issues/1/events".to_owned()),
        "{asked:?}"
    );
    assert!(
        asked
            .iter()
            .any(|a| a == "GET /pulls" || a == "GET /pulls 304"),
        "{asked:?}"
    );
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 1);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(|item| item.state)),
        Some(ItemState::Closed)
    );

    // Reopen, then merge: the timeline is read again each time.
    host.set(
        "/issues/1/events",
        r#"[{"event":"closed","actor":{"login":"ada"},"created_at":"2026-11-12T11:00:00Z"},
            {"event":"reopened","actor":{"login":"ada"},"created_at":"2026-11-12T11:05:00Z"}]"#
            .to_owned(),
    );
    view.update(cx, HostedView::toggle_open);
    read_again(cx, &host);
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 2);
    host.set(
        "/issues/1/events",
        r#"[{"event":"closed","actor":{"login":"ada"},"created_at":"2026-11-12T11:00:00Z"},
            {"event":"reopened","actor":{"login":"ada"},"created_at":"2026-11-12T11:05:00Z"},
            {"event":"merged","actor":{"login":"ada"},"created_at":"2026-11-12T11:10:00Z"}]"#
            .to_owned(),
    );
    host.answer_writes(
        "/pulls/1/merge",
        r#"{"merged":true,"sha":"fff"}"#.to_owned(),
    );
    view.update(cx, HostedView::merge);
    read_again(cx, &host);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(|item| item.state)),
        Some(ItemState::Merged)
    );
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 3);
}

#[gpui_kit::test]
fn why_something_failed_shows_wherever_the_pane_is_scrolled_to(cx: &mut TestAppContext) {
    use std::fmt::Write as _;

    let host = host();
    // A conversation long enough that the reply box is far below the
    // top, where the merge box is.
    let mut comments = String::from("[");
    for id in 1..=40 {
        let _ = write!(
            comments,
            r#"{}{{"id":{id},"user":{{"login":"grace"}},"body":"Comment {id}.","created_at":"2026-11-11T09:{id:02}:00Z"}}"#,
            if id == 1 { "" } else { "," }
        );
    }
    comments.push(']');
    host.set("/issues/1/comments", comments);
    let (_workspace, view, cx, _dir) = open(cx, &host);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_input("Looks good");
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.detail_scroll().0 > 0));
    assert!(cx.debug_bounds("hosted.action-error").is_none());
    // Scrolled down to the reply box, the last row: it shows whole, its
    // buttons too.
    view.read_with(cx, |view, _| {
        view.scroll_detail_to(view.detail_scroll().1 - 1, 0.);
    });
    settle(cx);
    let reply_shows = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.detail_row_shows(view.detail_scroll().1 - 1)
        })
    };
    assert!(reply_shows(cx));
    // The host fails the comment.
    host.fail_once("/issues/1/comments");
    cx.simulate_keystrokes(SEND);
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.action_error(1).is_some()));
    // The words stay in the box, which is still what's on screen, and
    // why they weren't sent is on screen too. Before, that was said
    // under the merge box only, 40 comments up: nothing seemed to happen.
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        "Looks good"
    );
    assert!(view.read_with(cx, |view, _| view.detail_scroll().0 > 0));
    let window = cx.update(|window, _| window.viewport_size());
    let error = cx
        .debug_bounds("hosted.action-error")
        .expect("why it failed is drawn");
    assert!(
        error.top() >= gpui_kit::px(0.) && error.bottom() <= window.height,
        "{error:?}"
    );
    // The line takes from the pane's height, and the pane, scrolled down
    // to the reply box, stays there: it kept its top, and the buttons
    // under the box went below the window's edge.
    assert!(reply_shows(cx));
    // Dismissed, it's gone.
    view.update(cx, HostedView::dismiss_action_error);
    settle(cx);
    assert!(cx.debug_bounds("hosted.action-error").is_none());
}

#[gpui_kit::test]
fn a_run_started_again_is_followed_once_the_host_queues_it(cx: &mut TestAppContext) {
    use bonsai_providers::CheckState;

    use super::open_screens::{run, runs_host};

    // Nothing is going: one run failed, one passed.
    let host = runs_host();
    let done = format!(
        r#"{{"workflow_runs":[{},{}]}}"#,
        run(10, "completed", r#""failure""#),
        run(9, "completed", r#""success""#),
    );
    host.set("/actions/runs?", done);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    let state = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.selected().map(|run| run.state))
    };
    let runs_reads = |cx: &mut VisualTestContext, host: &Host| {
        seen(cx, host)
            .iter()
            .filter(|asked| asked.starts_with("GET /actions/runs") && !asked.contains("/runs/"))
            .count()
    };
    assert_eq!(state(cx), Some(CheckState::Failure));

    // Re-run Failed Jobs: the host accepts it, and still lists the run as
    // failed for a moment.
    view.update(cx, |view, cx| view.rerun(true, cx));
    assert_eq!(runs_reads(cx, &host), 1);
    assert_eq!(state(cx), Some(CheckState::Failure));
    // A few seconds on it is queued. Before, nothing read the runs again
    // (none was going when they were read), so it stayed "failed" under
    // "Started again. It shows here once the host queues it." for good.
    host.set(
        "/actions/runs?",
        format!(
            r#"{{"workflow_runs":[{},{}]}}"#,
            run(10, "in_progress", "null"),
            run(9, "completed", r#""success""#),
        ),
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    assert_eq!(runs_reads(cx, &host), 1);
    assert_eq!(state(cx), Some(CheckState::Pending));
    // Now that it's going it is read every 20 seconds, until it's green.
    host.set(
        "/actions/runs?",
        format!(
            r#"{{"workflow_runs":[{},{}]}}"#,
            run(10, "completed", r#""success""#),
            run(9, "completed", r#""success""#),
        ),
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(21));
    assert_eq!(runs_reads(cx, &host), 1);
    assert_eq!(state(cx), Some(CheckState::Success));
    // Done: nothing more is read.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(120));
    assert_eq!(runs_reads(cx, &host), 0);
}

#[gpui_kit::test]
fn a_host_slow_to_queue_a_run_is_asked_a_few_times_then_left(cx: &mut TestAppContext) {
    use super::open_screens::{run, runs_host};

    let host = runs_host();
    host.set(
        "/actions/runs?",
        format!(
            r#"{{"workflow_runs":[{},{}]}}"#,
            run(10, "completed", r#""failure""#),
            run(9, "completed", r#""success""#),
        ),
    );
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.update(|window, _| window.activate_window());
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    view.update(cx, |view, cx| view.rerun(true, cx));
    // The host never queues it: the runs are read as it's accepted, then
    // 4, 12 and 28 seconds on, and no more.
    let mut reads = 0;
    for _ in 0..40 {
        reads += seen(cx, &host)
            .iter()
            .filter(|asked| asked.starts_with("GET /actions/runs") && !asked.contains("/runs/"))
            .count();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
    }
    assert_eq!(reads, 4);
}

#[gpui_kit::test]
fn a_pull_requests_checks_started_again_are_followed_once_queued(cx: &mut TestAppContext) {
    use bonsai_providers::CheckState;

    use crate::hosted::Checks;

    let failed = r#"{"total_count":1,"check_runs":[{"name":"macos","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/77/job/5"}]}"#;
    let host = host();
    host.set("/check-runs", failed.to_owned());
    let (_workspace, view, cx, _dir) = open(cx, &host);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    host.take();
    let reads = |cx: &mut VisualTestContext, host: &Host, seconds: u64| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(seconds));
        // A read of the checks asks for the statuses too; starting them
        // again reads the check runs alone, for their runs.
        seen(cx, host)
            .iter()
            .filter(|asked| asked.starts_with("GET /commits/abc1/status"))
            .count()
    };
    let state = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| match view.checks(1) {
            Some(Checks::Loaded(checks)) => Some(checks[0].state),
            _ => None,
        })
    };
    view.update(cx, HostedView::rerun_failed_checks);
    // Read 3 seconds on, when the host still lists the check as failed.
    assert_eq!(reads(cx, &host, 4), 1);
    assert_eq!(state(cx), Some(CheckState::Failure));
    // It queues it a moment later. Before, nothing read the checks
    // again, as none was running: "1 failing check" until Reload.
    host.set(
        "/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"macos","status":"in_progress","conclusion":null,"html_url":"https://github.com/ada/engine/actions/runs/77/job/5"}]}"#
            .to_owned(),
    );
    assert_eq!(reads(cx, &host, 6), 1);
    assert_eq!(state(cx), Some(CheckState::Pending));
    // Running: read every 20 seconds from then on.
    assert_eq!(reads(cx, &host, 21), 1);
    // A host that never queues it is asked three more times, then left.
    host.set("/check-runs", failed.to_owned());
    assert_eq!(reads(cx, &host, 21), 1);
    view.update(cx, HostedView::rerun_failed_checks);
    let mut asked = 0;
    for _ in 0..30 {
        asked += reads(cx, &host, 5);
    }
    assert_eq!(asked, 4);
}
