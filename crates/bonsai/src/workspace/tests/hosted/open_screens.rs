//! How many requests showing CI Runs, Releases and the Inbox sends, what
//! coming back to each reads again, and the rows their detail panes list.

use gpui_kit::TestAppContext;

use super::open_requests::{Host, asked, open_repository, settle};
use crate::{commands, inbox_view::InboxView};

const REMOTE: &str = "https://github.com/ada/engine.git";
const API: &str = "https://api.github.com/repos/ada/engine";

pub(super) fn run(id: u64, status: &str, conclusion: &str) -> String {
    format!(
        r#"{{"id":{id},"name":"CI","display_title":"Run {id}","head_branch":"main","head_sha":"abc{id}","event":"push","status":"{status}","conclusion":{conclusion},"created_at":"2026-12-01T09:00:00Z","html_url":"https://github.com/ada/engine/actions/runs/{id}","actor":{{"login":"grace"}}}}"#
    )
}

pub(super) fn runs_host() -> std::sync::Arc<Host> {
    Host::new(vec![
        (
            "/actions/runs?",
            format!(
                r#"{{"workflow_runs":[{},{},{}]}}"#,
                run(10, "completed", r#""failure""#),
                run(9, "completed", r#""success""#),
                run(8, "in_progress", "null"),
            ),
        ),
        (
            "/actions/runs/10/jobs",
            r#"{"jobs":[{"id":21,"name":"core","status":"completed","conclusion":"success","html_url":null},
  {"id":22,"name":"macos","status":"completed","conclusion":"failure","html_url":null}]}"#
                .to_owned(),
        ),
        (
            "/actions/runs/9/jobs",
            r#"{"jobs":[{"id":19,"name":"core","status":"completed","conclusion":"success","html_url":null}]}"#
                .to_owned(),
        ),
        (
            "/actions/runs/8/jobs",
            r#"{"jobs":[{"id":18,"name":"core","status":"in_progress","conclusion":null,"html_url":null}]}"#
                .to_owned(),
        ),
        (
            "/actions/runs/10/artifacts",
            r#"{"total_count":1,"artifacts":[{"id":31,"name":"test-results","size_in_bytes":2048,"expired":false,"expires_at":"2027-03-01T09:00:00Z"}]}"#
                .to_owned(),
        ),
        (
            "/check-runs/22/annotations",
            r#"[{"path":"src/lib.rs","start_line":2,"end_line":2,"annotation_level":"failure","title":"","message":"mismatched types"},
  {"path":"src/lib.rs","start_line":9,"end_line":9,"annotation_level":"warning","title":"","message":"unused variable"}]"#
                .to_owned(),
        ),
        (
            "/actions/runs/9/artifacts",
            r#"{"total_count":0,"artifacts":[]}"#.to_owned(),
        ),
        (
            "/actions/runs/8/artifacts",
            r#"{"total_count":0,"artifacts":[]}"#.to_owned(),
        ),
        (
            "/actions/jobs/22/logs",
            "2026-12-01T09:00:03.0000000Z error: 1 test failed\n".to_owned(),
        ),
        (
            "/actions/workflows?",
            r#"{"workflows":[{"id":11,"name":"CI","path":".github/workflows/ci.yml","state":"active"}]}"#
                .to_owned(),
        ),
    ])
}

#[gpui_kit::test]
fn showing_github_ci_runs(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    // The runs, the workflows that can be started, and the first run:
    // its jobs (asked for its annotations too, and sent once), its
    // artifacts, its failed job's annotations and that job's log.
    assert_eq!(
        asked(&host.take(), API),
        [
            "GET /actions/jobs/22/logs",
            "GET /actions/runs",
            "GET /actions/runs/10/artifacts",
            "GET /actions/runs/10/jobs",
            "GET /actions/workflows",
            "GET /check-runs/22/annotations",
        ]
    );
    // Its pane lists the top, two jobs, the failed one's two annotations,
    // and the artifacts' heading over one artifact.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 7));
    // Another run, which succeeded and is done: no annotations to read,
    // and no approvals to wait for.
    view.update(cx, |view, cx| view.select(9, cx));
    settle(cx);
    assert_eq!(
        asked(&host.take(), API),
        ["GET /actions/runs/9/artifacts", "GET /actions/runs/9/jobs"]
    );
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 3));
    // Back on the first: its annotations are kept, the rest is asked
    // about and hasn't changed.
    view.update(cx, |view, cx| view.select(10, cx));
    settle(cx);
    assert_eq!(
        asked(&host.take(), API),
        [
            "GET /actions/runs/10/artifacts 304",
            "GET /actions/runs/10/jobs 304"
        ]
    );
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 7));
    // A run is going, so the runs are read again after 20 seconds, with
    // the selected run's jobs.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(21));
    settle(cx);
    assert_eq!(
        asked(&host.take(), API),
        ["GET /actions/runs 304", "GET /actions/runs/10/jobs 304"]
    );
    // The run that's going: its jobs and artifacts, and whether it waits
    // for an approval; all asked about again with each poll.
    view.update(cx, |view, cx| view.select(8, cx));
    settle(cx);
    assert_eq!(
        asked(&host.take(), API),
        [
            "GET /actions/runs/8/artifacts",
            "GET /actions/runs/8/jobs",
            "GET /actions/runs/8/pending_deployments",
        ]
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(21));
    settle(cx);
    let poll = asked(&host.take(), API);
    assert_eq!(
        poll.iter()
            .filter(|asked| asked.contains("/actions/"))
            .collect::<Vec<_>>(),
        [
            "GET /actions/runs 304",
            "GET /actions/runs/8/artifacts 304",
            "GET /actions/runs/8/jobs 304",
            "GET /actions/runs/8/pending_deployments 304",
        ]
    );
}

#[gpui_kit::test]
fn showing_github_releases(cx: &mut TestAppContext) {
    let host = Host::new(vec![(
        "/releases?",
        r#"[{"id":71,"tag_name":"v1.2.0","name":"Engine 1.2","body":"Faster","draft":false,"prerelease":false,
   "published_at":"2026-12-01T10:00:00Z","author":{"login":"ada"},
   "html_url":"https://github.com/ada/engine/releases/tag/v1.2.0","assets":[
   {"name":"engine.tar.gz","browser_download_url":"https://github.com/ada/engine/releases/download/v1.2.0/engine.tar.gz","size":5,"download_count":0},
   {"name":"engine.zip","browser_download_url":"https://github.com/ada/engine/releases/download/v1.2.0/engine.zip","size":5,"download_count":0}]}]"#
            .to_owned(),
    )]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /releases"]);
    // Its pane lists the top, two files and the notes.
    let view = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 4));
    // Shown again, the list is asked about, and hasn't changed.
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    host.take();
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /releases 304"]);
}

/// How many times the notifications were asked for.
fn inbox_reads(seen: &[String]) -> usize {
    seen.iter()
        .filter(|asked| asked.ends_with("/notifications"))
        .count()
}

#[gpui_kit::test]
fn showing_the_github_inbox(cx: &mut TestAppContext) {
    let host = Host::new(vec![(
        "/notifications?",
        r#"[{"id":"11","reason":"review_requested","updated_at":"2026-12-02T09:00:00Z",
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}}]"#
            .to_owned(),
    )]);
    let (workspace, cx, _dir, opening) = open_repository(cx, REMOTE, false, &host);
    // Read as the repository opens, for the sidebar's count.
    assert_eq!(inbox_reads(&asked(&opening, API)), 1);
    // Shown, the Inbox has what was just read. One more before: the same
    // list again, whole, since GitHub's notifications aren't asked about
    // conditionally.
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    assert_eq!(asked(&host.take(), API), Vec::<String>::new());
    let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
    inbox.read_with(cx, |inbox, _| {
        assert_eq!(inbox.notifications().len(), 1);
        assert_eq!(inbox.selected().unwrap().title, "Add the sync bar");
    });
    // So it has shown again a moment later.
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    host.take();
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    assert_eq!(inbox_reads(&asked(&host.take(), API)), 0);
    // Shown a minute after that read, it's read again; Reload reads it
    // whenever it's asked.
    let later = std::time::Instant::now() + std::time::Duration::from_secs(61);
    inbox.update(cx, |inbox, cx| inbox.activate_at(later, cx));
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /notifications"]);
    inbox.update(cx, InboxView::reload);
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /notifications"]);
    // A read that failed is tried again as the Inbox next shows.
    host.fail_once("/notifications");
    inbox.update(cx, InboxView::reload);
    settle(cx);
    host.take();
    inbox.update(cx, InboxView::activate);
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /notifications"]);
    inbox.read_with(cx, |inbox, _| assert_eq!(inbox.notifications().len(), 1));
}

#[gpui_kit::test]
fn the_inbox_reads_again_for_another_account(cx: &mut TestAppContext) {
    use crate::accounts::Accounts;

    let host = Host::new(vec![(
        "/notifications?",
        r#"[{"id":"11","reason":"review_requested","updated_at":"2026-12-02T09:00:00Z",
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}}]"#
            .to_owned(),
    )]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    host.take();
    let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
    let env = workspace
        .read_with(cx, |w, _| w.hosted_env.clone())
        .unwrap();
    // Grace signs in in ada's place, outside the Accounts sheet: the list
    // ada read moments ago isn't hers, so showing the Inbox reads it again.
    let mut accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
    let ada = accounts.list()[0].clone();
    accounts.remove(&ada.key()).unwrap();
    let mut grace = ada.clone();
    grace.account.username = "grace".into();
    accounts
        .add(grace, &bonsai_keychain::Secret::new("t"))
        .unwrap();
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    host.take();
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    assert_eq!(asked(&host.take(), API), ["GET /notifications"]);
    inbox.read_with(cx, |inbox, _| assert_eq!(inbox.notifications().len(), 1));
    // Read for grace, it's fresh again.
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    host.take();
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    assert_eq!(inbox_reads(&asked(&host.take(), API)), 0);
    // Closing the Accounts sheet takes the read as stale, as accounts may
    // have changed in it.
    workspace.update_in(cx, |workspace, window, cx| {
        let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
        workspace.show_accounts_with(accounts, env.client.clone(), window, cx);
    });
    settle(cx);
    let sheet = workspace.read_with(cx, |w, _| w.accounts_sheet().cloned().unwrap());
    sheet.update(cx, |_, cx| {
        cx.emit(crate::accounts_sheet::AccountsEvent::Dismissed);
    });
    settle(cx);
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    assert_eq!(inbox_reads(&asked(&host.take(), API)), 0);
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    assert_eq!(inbox_reads(&asked(&host.take(), API)), 1);
}

#[gpui_kit::test]
fn a_closed_job_log_stays_closed_as_runs_are_polled(cx: &mut TestAppContext) {
    let host = runs_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    // The failed run's failed job's log opens on its own; closed, it
    // stays closed as the runs are read again while one is going.
    assert_eq!(
        view.read_with(cx, |view, _| view.open_log().map(|(job, _)| job.to_owned())),
        Some("22".to_owned())
    );
    view.update(cx, |view, cx| view.toggle_log("22".into(), cx));
    host.take();
    for _ in 0..2 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(21));
        settle(cx);
        assert!(view.read_with(cx, |view, _| view.open_log().is_none()));
    }
    let polled = asked(&host.take(), API);
    assert!(polled.contains(&"GET /actions/runs/10/jobs 304".to_owned()));
    assert!(!polled.iter().any(|asked| asked.contains("/logs")));
}

/// A release of `ada/engine`, as GitHub lists it.
fn release(id: u64, tag: &str) -> String {
    format!(
        r#"{{"id":{id},"tag_name":"{tag}","name":"Engine {tag}","body":"Faster","draft":false,"prerelease":false,"published_at":"2026-12-0{id}T10:00:00Z","author":{{"login":"ada"}},"html_url":"https://github.com/ada/engine/releases/tag/{tag}","assets":[]}}"#
    )
}

#[gpui_kit::test]
fn a_deleted_release_stays_gone_when_a_read_under_way_lists_it(cx: &mut TestAppContext) {
    use crate::releases_view::ReleasesView;
    let host = Host::new(vec![(
        "/releases?",
        format!("[{},{}]", release(2, "v1.1.0"), release(1, "v1.0.0")),
    )]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowReleases);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
    let tags = |cx: &mut gpui_kit::VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.releases()
                .iter()
                .map(|r| r.tag.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(tags(cx), ["v1.1.0", "v1.0.0"]);
    // The list is being read again, slowly, when v1.1.0 is deleted: the
    // host answers that read with the list as it was.
    let slow = host.hold_once("/releases");
    view.update(cx, ReleasesView::load);
    settle(cx);
    host.set("/releases?", format!("[{}]", release(1, "v1.0.0")));
    host.take();
    view.update(cx, ReleasesView::delete);
    settle(cx);
    assert_eq!(tags(cx), ["v1.0.0"]);
    // The read under way is dropped, and the list read again.
    assert_eq!(
        asked(&host.take(), API),
        ["GET /releases", "POST /releases/2"]
    );
    slow.send(()).unwrap_or_default();
    settle(cx);
    // Before, that read's answer put the deleted release back in the
    // list, until the next read.
    assert_eq!(tags(cx), ["v1.0.0"]);
    assert_eq!(
        view.read_with(cx, |view, _| view.notice().map(str::to_owned))
            .as_deref(),
        Some("Deleted Engine v1.1.0. Tag v1.1.0 is still there.")
    );
}

#[gpui_kit::test]
fn deleting_a_release_keeps_another_selected_meanwhile(cx: &mut TestAppContext) {
    use crate::releases_view::ReleasesView;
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
    view.update(cx, |view, cx| view.select("v1.1.0", cx));
    // The host is slow to delete v1.1.0, and v1.0.0 is selected meanwhile.
    let slow = host.hold_once("/releases/2");
    view.update(cx, ReleasesView::delete);
    settle(cx);
    view.update(cx, |view, cx| view.select("v1.0.0", cx));
    slow.send(()).unwrap();
    settle(cx);
    // Before, the selection jumped to the first release, v1.2.0.
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(|r| r.tag.clone()))
            .as_deref(),
        Some("v1.0.0")
    );
    assert_eq!(view.read_with(cx, |view, _| view.releases().len()), 2);
}

/// A review request's notification, as GitHub lists it.
fn review_request(id: u64, title: &str, at: &str) -> String {
    format!(
        r#"{{"id":"{id}","reason":"review_requested","updated_at":"{at}","subject":{{"title":"{title}","url":"https://api.github.com/repos/ada/engine/pulls/4{id}","type":"PullRequest"}}}}"#
    )
}

#[gpui_kit::test]
fn a_notification_marked_read_stays_gone_while_the_host_still_lists_it(cx: &mut TestAppContext) {
    let both = format!(
        "[{},{}]",
        review_request(2, "Add the sync bar", "2026-12-02T09:00:00Z"),
        review_request(1, "Fix the spacing", "2026-12-01T09:00:00Z")
    );
    let host = Host::new(vec![("/notifications?", both)]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
    let titles = |cx: &mut gpui_kit::VisualTestContext| {
        inbox.read_with(cx, |inbox, _| {
            inbox
                .notifications()
                .iter()
                .map(|n| n.title.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(titles(cx), ["Add the sync bar", "Fix the spacing"]);
    // The list is being read again, slowly, as after a fetch, when the
    // first is marked read: that read's answer still lists it.
    let slow = host.hold_once("/notifications");
    inbox.update(cx, InboxView::load);
    settle(cx);
    inbox.update(cx, |inbox, cx| inbox.mark_read(vec!["2".to_owned()], cx));
    settle(cx);
    assert_eq!(titles(cx), ["Fix the spacing"]);
    slow.send(()).unwrap();
    settle(cx);
    // Before, it was back in the list, unread, until the next read.
    assert_eq!(titles(cx), ["Fix the spacing"]);
    // So too when the host is slow to take it off its list.
    inbox.update(cx, InboxView::load);
    settle(cx);
    assert_eq!(titles(cx), ["Fix the spacing"]);
    // News on it shows it again.
    host.set(
        "/notifications?",
        format!(
            "[{},{}]",
            review_request(2, "Add the sync bar", "2026-12-03T09:00:00Z"),
            review_request(1, "Fix the spacing", "2026-12-01T09:00:00Z")
        ),
    );
    inbox.update(cx, InboxView::load);
    settle(cx);
    assert_eq!(titles(cx), ["Add the sync bar", "Fix the spacing"]);
}

#[gpui_kit::test]
fn an_inbox_that_could_not_be_read_again_keeps_its_list(cx: &mut TestAppContext) {
    let host = Host::new(vec![(
        "/notifications?",
        format!(
            "[{},{}]",
            review_request(2, "Add the sync bar", "2026-12-02T09:00:00Z"),
            review_request(1, "Fix the spacing", "2026-12-01T09:00:00Z")
        ),
    )]);
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowInbox);
    settle(cx);
    let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
    let shown = |cx: &mut gpui_kit::VisualTestContext| {
        inbox.read_with(cx, |inbox, _| {
            (
                inbox.notifications().len(),
                inbox.selected().map(|n| n.title.clone()),
                inbox.stale().map(str::to_owned),
            )
        })
    };
    inbox.update(cx, |inbox, cx| inbox.select("1", cx));
    // Read again, as after every fetch, and the host fails. Before, the
    // list gave way to "Bonsai could not read your notifications" until
    // a read worked.
    host.fail_once("/notifications");
    inbox.update(cx, InboxView::load);
    settle(cx);
    assert!(cx.debug_bounds("inbox.list").is_some());
    assert_eq!(
        shown(cx),
        (
            2,
            Some("Fix the spacing".to_owned()),
            Some("github.com answered with HTTP 500.".to_owned())
        )
    );
    assert!(cx.debug_bounds("inbox.stale").is_some());
    // The next read that works says so no more.
    inbox.update(cx, InboxView::load);
    settle(cx);
    assert_eq!(shown(cx), (2, Some("Fix the spacing".to_owned()), None));
    assert!(cx.debug_bounds("inbox.stale").is_none());
}
