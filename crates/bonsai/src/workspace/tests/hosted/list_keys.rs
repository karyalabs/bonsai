//! The arrow keys in the lists of CI Runs, Releases and the Inbox: the
//! selection moves, its row scrolls into view, and a held key reads only
//! the run it stops on.

use gpui_kit::TestAppContext;

use super::open_requests::{Host, asked, open_repository, settle};
use super::open_screens::run;
use crate::{
    commands,
    list_keys::{ListMove, SETTLE},
};

const REMOTE: &str = "https://github.com/ada/engine.git";
const API: &str = "https://api.github.com/repos/ada/engine";

/// Forty runs, #40 first, each with one job.
fn forty_runs() -> std::sync::Arc<Host> {
    let runs: Vec<String> = (1..=40)
        .rev()
        .map(|id| run(id, "completed", r#""success""#))
        .collect();
    Host::new(vec![
        (
            "/actions/runs?",
            format!(r#"{{"workflow_runs":[{}]}}"#, runs.join(",")),
        ),
        (
            "/jobs",
            r#"{"jobs":[{"id":19,"name":"core","status":"completed","conclusion":"success","html_url":null}]}"#
                .to_owned(),
        ),
    ])
}

/// Which runs' jobs were asked for.
fn jobs_read(seen: &[String]) -> Vec<String> {
    seen.iter()
        .filter(|asked| asked.ends_with("/jobs"))
        .cloned()
        .collect()
}

#[gpui_kit::test]
fn the_arrow_keys_move_through_ci_runs(cx: &mut TestAppContext) {
    let host = forty_runs();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    let selected = |cx: &mut gpui_kit::VisualTestContext| {
        view.read_with(cx, |view, _| view.selected().map(|run| run.id))
    };
    assert_eq!(selected(cx), Some(40));
    host.take();
    // The command that shows the runs gives their list the keyboard: ↓
    // selects the next run and reads it. Before, only a click selected
    // a run.
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(cx), Some(39));
    assert_eq!(
        jobs_read(&asked(&host.take(), API)),
        ["GET /actions/runs/39/jobs"]
    );
    cx.simulate_keystrokes("up");
    settle(cx);
    assert_eq!(selected(cx), Some(40));
    // End goes to the last run, far below: the list scrolls to it.
    assert!(view.read_with(cx, |view, _| view.list_scrolled()) < 1.);
    cx.simulate_keystrokes("end");
    settle(cx);
    assert_eq!(selected(cx), Some(1));
    assert!(view.read_with(cx, |view, _| view.list_scrolled()) > 100.);
    cx.simulate_keystrokes("home");
    settle(cx);
    assert_eq!(selected(cx), Some(40));
    assert!(view.read_with(cx, |view, _| view.list_scrolled()) < 1.);
    // A key with a modifier is the app's, not the list's.
    cx.simulate_keystrokes("shift-down");
    settle(cx);
    assert_eq!(selected(cx), Some(40));
}

#[gpui_kit::test]
fn a_held_arrow_key_reads_only_the_run_it_stops_on(cx: &mut TestAppContext) {
    let host = forty_runs();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    for _ in 0..5 {
        view.update(cx, |view, cx| {
            view.move_selection(ListMove::Down, true, cx);
        });
        settle(cx);
    }
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(|run| run.id)),
        Some(35)
    );
    // Nothing is read of the runs passed, nor of #35 until it rests.
    assert_eq!(jobs_read(&asked(&host.take(), API)), Vec::<String>::new());
    cx.executor().advance_clock(SETTLE);
    settle(cx);
    assert_eq!(
        jobs_read(&asked(&host.take(), API)),
        ["GET /actions/runs/35/jobs"]
    );
    assert!(view.read_with(cx, |view, _| view.jobs().is_some()));
    // A click on the run a held key stopped on reads it at once.
    view.update(cx, |view, cx| {
        view.move_selection(ListMove::Down, true, cx);
    });
    view.update(cx, |view, cx| view.select(34, cx));
    settle(cx);
    assert_eq!(
        jobs_read(&asked(&host.take(), API)),
        ["GET /actions/runs/34/jobs"]
    );
    cx.executor().advance_clock(SETTLE);
    settle(cx);
    assert_eq!(jobs_read(&asked(&host.take(), API)), Vec::<String>::new());
}

#[gpui_kit::test]
fn the_arrow_keys_move_through_releases(cx: &mut TestAppContext) {
    let release = |id: u64, tag: &str| {
        format!(
            r#"{{"id":{id},"tag_name":"{tag}","name":"Engine {tag}","body":"Faster","draft":false,"prerelease":false,"published_at":"2026-12-0{id}T10:00:00Z","author":{{"login":"ada"}},"html_url":"https://github.com/ada/engine/releases/tag/{tag}","assets":[]}}"#
        )
    };
    let host = Host::new(vec![(
        "/releases?",
        format!(
            "[{},{},{}]",
            release(3, "v1.2.0"),
            release(2, "v1.1.0"),
            release(1, "v1.0.0")
        ),
    )]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
    let selected = |cx: &mut gpui_kit::VisualTestContext| {
        view.read_with(cx, |view, _| view.selected().map(|r| r.tag.clone()))
    };
    assert_eq!(selected(cx).as_deref(), Some("v1.2.0"));
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(cx).as_deref(), Some("v1.1.0"));
    cx.simulate_keystrokes("end");
    settle(cx);
    assert_eq!(selected(cx).as_deref(), Some("v1.0.0"));
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(cx).as_deref(), Some("v1.0.0"));
    cx.simulate_keystrokes("up");
    settle(cx);
    assert_eq!(selected(cx).as_deref(), Some("v1.1.0"));
}

#[gpui_kit::test]
fn the_arrow_keys_move_through_the_inbox(cx: &mut TestAppContext) {
    let thread = |id: u64, title: &str| {
        format!(
            r#"{{"id":"{id}","reason":"review_requested","updated_at":"2026-12-0{id}T09:00:00Z","subject":{{"title":"{title}","url":"https://api.github.com/repos/ada/engine/pulls/4{id}","type":"PullRequest"}}}}"#
        )
    };
    let host = Host::new(vec![(
        "/notifications?",
        format!(
            "[{},{}]",
            thread(2, "Add the sync bar"),
            thread(1, "Fix the spacing")
        ),
    )]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
    let selected = |cx: &mut gpui_kit::VisualTestContext| {
        inbox.read_with(cx, |inbox, _| inbox.selected().map(|n| n.title.clone()))
    };
    assert_eq!(selected(cx).as_deref(), Some("Add the sync bar"));
    host.take();
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(cx).as_deref(), Some("Fix the spacing"));
    cx.simulate_keystrokes("up");
    settle(cx);
    assert_eq!(selected(cx).as_deref(), Some("Add the sync bar"));
    // Moving through the inbox marks nothing read.
    assert_eq!(asked(&host.take(), API), Vec::<String>::new());
    assert_eq!(
        inbox.read_with(cx, |inbox, _| inbox.notifications().len()),
        2
    );
}

#[gpui_kit::test]
fn the_apps_commands_work_after_a_list_had_the_keyboard(cx: &mut TestAppContext) {
    use super::Section;
    let host = forty_runs();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    let section =
        |cx: &mut gpui_kit::VisualTestContext| workspace.read_with(cx, |w, _| w.section());
    for show in [
        Section::Runs,
        Section::Releases,
        Section::Inbox,
        Section::PullRequests,
    ] {
        match show {
            Section::Runs => cx.dispatch_action(commands::ShowRuns),
            Section::Releases => cx.dispatch_action(commands::ShowReleases),
            Section::Inbox => cx.dispatch_action(commands::ShowInbox),
            _ => cx.dispatch_action(commands::ShowPullRequests),
        }
        settle(cx);
        assert_eq!(section(cx), show);
        cx.simulate_keystrokes("down");
        settle(cx);
        // The screen is left with the keyboard on its list, which no
        // longer draws: the workspace takes it back, or GPUI would drop
        // every command from then on.
        cx.dispatch_action(commands::ShowHistory);
        settle(cx);
        assert_eq!(section(cx), Section::History);
        cx.dispatch_action(commands::ShowChanges);
        settle(cx);
        assert_eq!(section(cx), Section::Changes, "after {show:?}");
    }
}

/// The host's account is gone while a list has the keyboard: "Connect an
/// account" takes the list's place, and the workspace takes the keyboard
/// back, or GPUI would drop every command from then on.
#[gpui_kit::test]
fn the_apps_commands_work_after_connect_an_account_replaced_a_list(cx: &mut TestAppContext) {
    use super::Section;
    let host = forty_runs();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    assert!(cx.update(|window, cx| view.read(cx).list_focused(window)));
    let root = dir.path().canonicalize().unwrap();
    std::fs::remove_file(crate::accounts::accounts_path(&root)).unwrap();
    workspace.update(cx, |w, cx| {
        *w.connected.borrow_mut() = None;
        cx.notify();
    });
    settle(cx);
    assert!(!cx.update(|window, cx| view.read(cx).list_focused(window)));
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::Changes
    );
}
