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
pub(super) const SEND: &str = if cfg!(target_os = "macos") {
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

#[gpui_kit::test]
fn a_failed_read_again_keeps_the_line_comments_shown(cx: &mut TestAppContext) {
    let host = host();
    host.set(
        "/pulls/1/comments",
        r#"[{"id":9,"path":"src/short.rs","line":1,"side":"RIGHT","user":{"login":"grace"},"body":"Why b?","created_at":"2026-11-12T10:00:00Z"}]"#
            .to_owned(),
    );
    let (_workspace, view, cx, _dir) = open(cx, &host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            (
                view.line_comments(1).len(),
                view.line_comments_stale(1).map(str::to_owned),
            )
        })
    };
    assert_eq!(shown(cx), (1, None));
    // The host is down as they're read again: the thread stays on its
    // line, under why it wasn't updated. Before, it left the diff, as
    // if nobody had commented.
    host.fail("/pulls/1/comments", 1, 502, &[]);
    host.take();
    view.update(cx, HostedView::reload);
    let sent = seen(cx, &host);
    assert!(
        sent.contains(&"GET /pulls/1/comments".to_owned()),
        "{sent:?}"
    );
    assert_eq!(
        shown(cx),
        (1, Some("github.com answered with HTTP 502.".to_owned()))
    );
    // Read again by itself after a while, and the line goes.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    let sent = seen(cx, &host);
    assert!(
        sent.contains(&"GET /pulls/1/comments".to_owned()),
        "{sent:?}"
    );
    assert_eq!(shown(cx), (1, None));
    // A host that won't have it (the pull request is gone) isn't asked
    // over and over.
    host.fail("/pulls/1/comments", 1, 404, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    host.take();
    assert_eq!(shown(cx).0, 1);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(120));
    let sent = seen(cx, &host);
    assert!(
        !sent.contains(&"GET /pulls/1/comments".to_owned()),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn a_failed_read_is_read_again_after_another_pull_request_was_read(cx: &mut TestAppContext) {
    let host = host();
    host.set(
        "/pulls/1/comments",
        r#"[{"id":9,"path":"src/short.rs","line":1,"side":"RIGHT","user":{"login":"grace"},"body":"Why b?","created_at":"2026-11-12T10:00:00Z"}]"#
            .to_owned(),
    );
    let (_workspace, view, cx, _dir) = open(cx, &host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let stale = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.line_comments_stale(1).map(str::to_owned))
    };
    // Pull request 1's line comments fail as they're read again.
    host.fail("/pulls/1/comments", 1, 502, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert!(stale(cx).is_some());
    // Pull request 2's read works, and the wait for 1's runs out while 2
    // shows. Before, 2's read called off 1's read again, and a wait that
    // ran out with 1 not showing did nothing: the line stayed for good.
    view.update(cx, |view, cx| view.select(2, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(2)
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.line_comments_stale(2).map(str::to_owned)),
        None
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    settle(cx);
    host.take();
    // Back on 1, they're read again, and the line goes.
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    let sent = seen(cx, &host);
    assert!(
        sent.contains(&"GET /pulls/1/comments".to_owned()),
        "{sent:?}"
    );
    assert_eq!(stale(cx), None);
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
fn a_pull_request_opened_as_another_tab_shows_badges_its_own_tab(cx: &mut TestAppContext) {
    let host = host();
    let created = pull(8, "feature/new", "ada/engine", false);
    host.answer_writes("/repos/ada/engine/pulls", created.clone());
    let (workspace, _view, cx, dir) = open_on_a_pushed_branch(cx, &host);
    let badge = |cx: &mut VisualTestContext, tab: usize| {
        workspace.read_with(cx, |w, cx| {
            w.tabs[tab]
                .branch_pull
                .read(cx)
                .badge("feature/new")
                .map(|badge| badge.number)
        })
    };
    cx.dispatch_action(commands::CreatePullRequest);
    settle(cx);
    let sheet = workspace
        .read_with(cx, |w, _| w.create_pull_sheet().cloned())
        .expect("the sheet opens");
    // Another repository comes to the front while the sheet is open.
    let other = dir.path().canonicalize().unwrap().join("other");
    bonsai_git::Repository::init(
        &bonsai_git::Git::locate(None).unwrap(),
        &other,
        Some("main"),
    )
    .unwrap();
    workspace.update(cx, |w, cx| w.open_path(&other, true, cx).unwrap());
    settle(cx);
    assert_eq!(workspace.read_with(cx, |w, _| w.active), 1);
    host.set(
        "/repos/ada/engine/pulls?",
        format!(
            "[{created},{},{}]",
            pull(1, "feature", "ada/engine", false),
            pull(2, "other", "ada/engine", false)
        ),
    );
    host.set("/pulls/8", created);
    sheet.update(cx, crate::create_pull_sheet::CreatePullSheet::submit);
    settle(cx);
    // Before, the tab in front had its badges read again, and the one
    // the pull request was opened from waited for a fetch.
    assert_eq!(badge(cx, 0), Some(8));
}

#[gpui_kit::test]
fn something_opened_under_a_search_is_listed(cx: &mut TestAppContext) {
    use crate::hosted::Involves;

    let host = host();
    let (_workspace, view, cx, _dir) = open(cx, &host);
    let created = view.read_with(cx, |view, _| {
        let mut one = view.selected().cloned().unwrap();
        one.number = 8;
        one.title = "New thing".to_owned();
        one
    });
    let search = view.read_with(cx, |view, _| view.search_input().cloned().unwrap());
    cx.update(|window, cx| search.update(cx, |input, cx| input.focus(window, cx)));
    cx.simulate_input("zebra");
    settle(cx);
    view.update(cx, |view, cx| {
        view.set_involves(Involves::ReviewRequested, cx);
    });
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.shown().is_empty()));
    view.update(cx, |view, cx| view.show_created(created, cx));
    settle(cx);
    // Before, it was selected but not listed: neither the search nor
    // "review requested" took it in.
    view.read_with(cx, |view, _| {
        assert_eq!(view.selected().map(|item| item.number), Some(8));
        assert!(view.shown().iter().any(|item| item.number == 8));
        assert_eq!(view.involves(), Involves::Everyone);
    });
    assert_eq!(
        search.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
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
    // Dismissed by its ×, it's gone.
    let dismiss = cx
        .debug_bounds("hosted.action-error.dismiss")
        .expect("the × is drawn");
    cx.simulate_click(dismiss.center(), gpui_kit::Modifiers::default());
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.action_error(1).is_none()));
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
    let note = "Started again. It shows here once the host queues it.";
    let notice =
        |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.notice().map(str::to_owned));
    assert_eq!(notice(cx).as_deref(), Some(note));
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
    // It shows as running: the note that it will is gone. Before, it
    // stayed under the running run.
    assert_eq!(notice(cx), None);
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

/// The timeline's events and where the reviews stand, as the host has
/// them; `events` closed events, and an approval by each of `approved`.
fn set_timeline(host: &Host, events: usize, approved: &[&str]) {
    let events: Vec<String> = (0..events)
        .map(|i| {
            format!(
                r#"{{"event":"closed","actor":{{"login":"ada"}},"created_at":"2026-11-12T11:{i:02}:00Z"}}"#
            )
        })
        .collect();
    host.set("/issues/1/events", format!("[{}]", events.join(",")));
    let reviews: Vec<String> = approved
        .iter()
        .enumerate()
        .map(|(i, login)| {
            format!(
                r#"{{"id":{i},"user":{{"login":"{login}"}},"state":"APPROVED","submitted_at":"2026-11-12T10:00:00Z"}}"#
            )
        })
        .collect();
    host.set("/pulls/1/reviews", format!("[{}]", reviews.join(",")));
}

/// Who the reviewers row says approved the shown pull request.
fn approved_by(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        view.shown_reviewers(&item)
            .into_iter()
            .filter(|status| status.state == bonsai_providers::ReviewState::Approved)
            .map(|status| status.reviewer.name().to_owned())
            .collect()
    })
}

#[gpui_kit::test]
fn a_failed_read_again_keeps_the_timeline_and_reviews_shown(cx: &mut TestAppContext) {
    let host = host();
    set_timeline(&host, 1, &["linus"]);
    let (_workspace, view, cx, _dir) = open(cx, &host);
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 1);
    assert_eq!(approved_by(&view, cx), ["linus"]);

    // Closed here: both are read again, and both reads fail.
    set_timeline(&host, 2, &["linus"]);
    host.fail_once("/issues/1/events");
    host.fail_once("/pulls/1/reviews");
    view.update(cx, HostedView::toggle_open);
    settle(cx);
    // Before, the timeline went empty and the reviews back to as asked.
    assert_eq!(approved_by(&view, cx), ["linus"]);
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 1);
    // Not asked again with each frame drawn.
    host.take();
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        settle(cx);
    }
    assert!(
        !seen(cx, &host)
            .iter()
            .any(|asked| asked.starts_with("GET /issues/1/events")),
        "asked again as it drew"
    );
    // Read again with the list, they're in.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 2);
    assert_eq!(approved_by(&view, cx), ["linus"]);
}

#[gpui_kit::test]
fn an_older_answer_doesnt_replace_a_newer_one(cx: &mut TestAppContext) {
    let host = host();
    set_timeline(&host, 1, &["linus"]);
    let (_workspace, view, cx, _dir) = open(cx, &host);

    // Closed here, and the host is slow to say so.
    set_timeline(&host, 2, &["linus", "barbara"]);
    let events = host.hold_once("/issues/1/events");
    let reviews = host.hold_once("/pulls/1/reviews");
    view.update(cx, HostedView::toggle_open);
    settle(cx);
    // Reopened, and this answer comes first.
    set_timeline(&host, 3, &[]);
    view.update(cx, HostedView::toggle_open);
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 3);
    assert_eq!(approved_by(&view, cx), Vec::<String>::new());
    // The first answers come last. Before, they replaced the newer ones.
    events.send(()).unwrap();
    reviews.send(()).unwrap();
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.events(1).len()), 3);
    assert_eq!(approved_by(&view, cx), Vec::<String>::new());
}

/// Reads of pull request `number`'s checks for its head `sha` as `seconds`
/// go by.
fn checks_reads(cx: &mut VisualTestContext, host: &Host, sha: &str, seconds: u64) -> usize {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    let status = format!("GET /commits/{sha}/status");
    seen(cx, host)
        .iter()
        .filter(|asked| asked.starts_with(&status))
        .count()
}

#[gpui_kit::test]
fn checks_started_again_arent_followed_once_another_is_shown(cx: &mut TestAppContext) {
    let failed = r#"{"total_count":1,"check_runs":[{"name":"macos","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/77/job/5"}]}"#;
    let host = host();
    host.set("/check-runs", failed.to_owned());
    let (_workspace, view, cx, _dir) = open(cx, &host);
    cx.update(|window, _| window.activate_window());
    view.update(cx, |view, cx| view.select(2, cx));
    settle(cx);
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    host.take();
    view.update(cx, HostedView::rerun_failed_checks);
    settle(cx);
    // Another pull request shows before they're read.
    view.update(cx, |view, cx| view.select(2, cx));
    assert_eq!(checks_reads(cx, &host, "abc1", 4), 0);
    // Back, and read again with the list: once. Before, the reads that
    // follow checks started again came after it, 6, 12 and 24 seconds on.
    view.update(cx, |view, cx| view.select(1, cx));
    view.update(cx, HostedView::reload);
    let mut reads = 0;
    for _ in 0..12 {
        reads += checks_reads(cx, &host, "abc1", 5);
    }
    assert_eq!(reads, 1);
}

#[gpui_kit::test]
fn checks_started_again_arent_followed_once_the_head_moves(cx: &mut TestAppContext) {
    let failed = r#"{"total_count":1,"check_runs":[{"name":"macos","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/77/job/5"}]}"#;
    let host = host();
    host.set("/check-runs", failed.to_owned());
    let (_workspace, view, cx, _dir) = open(cx, &host);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    host.take();
    view.update(cx, HostedView::rerun_failed_checks);
    settle(cx);
    // The read that follows is slow to come back.
    let slow = host.hold_once("/commits/abc1/check-runs");
    checks_reads(cx, &host, "abc1", 4);
    // Meanwhile a push moves the head.
    let moved = pull(1, "feature", "ada/engine", false)
        .replace("abc1", "abc9")
        .replace("2026-11-12T09:00:00Z", "2026-11-12T12:00:00Z");
    host.set(
        "/repos/ada/engine/pulls?",
        format!("[{moved},{}]", pull(2, "other", "ada/engine", false)),
    );
    host.set("/pulls/1", moved);
    view.update(cx, HostedView::reload);
    settle(cx);
    drop(slow);
    // The new head's checks are read as it shows, and no more: they
    // weren't started again. Before, they were followed as if they had.
    let mut reads = checks_reads(cx, &host, "abc9", 0);
    for _ in 0..12 {
        reads += checks_reads(cx, &host, "abc9", 5);
    }
    assert_eq!(reads, 1);
}

/// CI Runs with one failed run, shown; the host as the test sets it up.
fn open_runs<'a>(
    cx: &'a mut TestAppContext,
    host: &std::sync::Arc<Host>,
) -> (
    gpui_kit::Entity<crate::runs_view::RunsView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    use super::open_screens::run;

    host.set(
        "/actions/runs?",
        format!(
            r#"{{"workflow_runs":[{},{}]}}"#,
            run(10, "completed", r#""failure""#),
            run(9, "completed", r#""success""#),
        ),
    );
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, host);
    cx.update(|window, _| window.activate_window());
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    host.take();
    (view, cx, dir)
}

/// Reads of the runs list as `seconds` go by.
fn runs_listed(cx: &mut VisualTestContext, host: &Host, seconds: u64) -> usize {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    seen(cx, host)
        .iter()
        .filter(|asked| asked.starts_with("GET /actions/runs") && !asked.contains("/runs/"))
        .count()
}

#[gpui_kit::test]
fn a_run_started_again_waits_as_the_host_says_before_reading_again(cx: &mut TestAppContext) {
    let host = super::open_screens::runs_host();
    let (view, cx, _dir) = open_runs(cx, &host);
    // The read as the host accepts it fails: reads wait a while now.
    host.fail_once("/actions/runs");
    view.update(cx, |view, cx| view.rerun(true, cx));
    assert_eq!(runs_listed(cx, &host, 0), 1);
    // Before, the first of the reads that follow came 4 seconds on all
    // the same.
    assert_eq!(runs_listed(cx, &host, 5), 0);
    assert_eq!(runs_listed(cx, &host, 20), 0);
}

#[gpui_kit::test]
fn a_run_started_again_isnt_read_over_a_read_on_its_way(cx: &mut TestAppContext) {
    let host = super::open_screens::runs_host();
    let (view, cx, _dir) = open_runs(cx, &host);
    // The read as the host accepts it is slow to come back.
    let slow = host.hold_once("/actions/runs");
    view.update(cx, |view, cx| view.rerun(true, cx));
    assert_eq!(runs_listed(cx, &host, 0), 1);
    // Before, the read 4 seconds on started it again.
    assert_eq!(runs_listed(cx, &host, 5), 0);
    drop(slow);
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.selected().is_some()));
}

/// What was sent to the host since the last look, rather than read
/// from it.
fn posted(cx: &mut VisualTestContext, host: &Host) -> Vec<String> {
    seen(cx, host)
        .into_iter()
        .filter(|asked| !asked.starts_with("GET "))
        .collect()
}

/// The repository [`open`] made, with `new.txt` staged and an identity
/// to commit with; its Changes read again.
fn stage_a_file(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    cx: &mut VisualTestContext,
    dir: &tempfile::TempDir,
) -> std::path::PathBuf {
    let local = dir.path().canonicalize().unwrap().join("engine");
    super::git(&local, &["config", "user.name", "Ada Lovelace"]);
    super::git(&local, &["config", "user.email", "ada@example.com"]);
    super::git(&local, &["config", "commit.gpgsign", "false"]);
    std::fs::write(local.join("new.txt"), "new\n").unwrap();
    super::git(&local, &["add", "new.txt"]);
    let _ = workspace;
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    local
}

/// The summaries of the commits on `local`'s branch, newest first.
fn commits(local: &std::path::Path) -> Vec<String> {
    super::git(local, &["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Writes `summary` in the Changes commit box.
fn write_commit_message(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    cx: &mut VisualTestContext,
    summary: &str,
) {
    let composer = workspace.read_with(cx, |w, cx| {
        w.tabs[w.active]
            .changes
            .read(cx)
            .composer()
            .cloned()
            .unwrap()
    });
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| composer.set_message(summary, window, cx));
    });
    settle(cx);
}

#[gpui_kit::test]
fn the_send_key_commits_once_pull_requests_is_left_by_keyboard(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, dir) = open(cx, &host);
    let local = stage_a_file(&workspace, cx, &dir);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_input("Looks good");
    settle(cx);
    cx.dispatch_action(commands::ShowChanges);
    settle(cx);
    // The keyboard is the window's again, not the hidden reply box's.
    assert!(cx.update(|window, cx| { workspace.read(cx).focus.is_focused(window) }));
    write_commit_message(&workspace, cx, "Add new");
    host.take();
    // Before, the key sent the comment from Changes, and didn't commit.
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), Vec::<String>::new());
    assert_eq!(commits(&local), ["Add new", "Start"]);
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        "Looks good"
    );
}

#[gpui_kit::test]
fn a_hidden_view_leaves_the_send_key_alone(cx: &mut TestAppContext) {
    let host = host();
    let (_workspace, view, cx, _dir) = open(cx, &host);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_input("Looks good");
    settle(cx);
    // Hidden, with the keyboard still in its box.
    view.update(cx, |view, cx| view.set_shown(false, cx));
    host.take();
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), Vec::<String>::new());
}

/// The section the workspace shows.
fn section(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    cx: &mut VisualTestContext,
) -> Section {
    workspace.read_with(cx, |w, _| w.section())
}

/// Puts the keyboard in `input`, at the end of what it holds.
fn focus<T: gpui_kit::Focusable + 'static>(
    cx: &mut VisualTestContext,
    input: &gpui_kit::Entity<T>,
) {
    cx.update(|window, cx| {
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    settle(cx);
}

#[gpui_kit::test]
fn the_send_key_in_the_search_does_nothing(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, dir) = open(cx, &host);
    let local = stage_a_file(&workspace, cx, &dir);
    write_commit_message(&workspace, cx, "Add new");
    let search = view.read_with(cx, |view, _| view.search_input().cloned().unwrap());
    focus(cx, &search);
    cx.simulate_input("other");
    settle(cx);
    host.take();
    // Before, the key was Commit's: it left for Changes and committed.
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), Vec::<String>::new());
    assert_eq!(section(&workspace, cx), Section::PullRequests);
    assert_eq!(commits(&local), ["Start"]);
}

#[gpui_kit::test]
fn the_send_key_saves_a_comment_being_edited(cx: &mut TestAppContext) {
    let host = host();
    host.set(
        "/issues/1/comments",
        r#"[{"id":7,"user":{"login":"ada"},"body":"Looks good","created_at":"2026-11-12T10:00:00Z"}]"#
            .to_owned(),
    );
    host.answer_writes(
        "/issues/comments/7",
        r#"{"id":7,"user":{"login":"ada"},"body":"Looks good!","created_at":"2026-11-12T10:00:00Z"}"#
            .to_owned(),
    );
    let (workspace, view, cx, _dir) = open(cx, &host);
    view.update_in(cx, |view, window, cx| view.edit_comment("7", window, cx));
    settle(cx);
    cx.simulate_input("!");
    settle(cx);
    host.take();
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), ["POST /issues/comments/7"]);
    assert_eq!(section(&workspace, cx), Section::PullRequests);
    assert!(view.read_with(cx, |view, _| view.comment_edit().is_none()));
}

#[gpui_kit::test]
fn the_send_key_saves_the_title_and_description_being_edited(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, _dir) = open(cx, &host);
    for in_body in [false, true] {
        view.update_in(cx, HostedView::start_edit);
        settle(cx);
        if in_body {
            let body = view.read_with(cx, |view, _| view.editing().unwrap().body.clone());
            focus(cx, &body);
        }
        cx.simulate_input(" again");
        settle(cx);
        host.take();
        cx.simulate_keystrokes(SEND);
        assert_eq!(
            posted(cx, &host),
            ["POST /issues/1"],
            "in the body: {in_body}"
        );
        assert_eq!(section(&workspace, cx), Section::PullRequests);
        assert!(view.read_with(cx, |view, _| view.editing().is_none()));
    }
}

#[gpui_kit::test]
fn the_send_key_in_the_merge_message_does_nothing(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, dir) = open(cx, &host);
    let local = stage_a_file(&workspace, cx, &dir);
    write_commit_message(&workspace, cx, "Add new");
    view.update_in(cx, HostedView::toggle_merge_message);
    settle(cx);
    let (title, body) = view.read_with(cx, |view, _| {
        let message = view.merge_message().unwrap();
        (message.title.clone(), message.body.clone())
    });
    for in_body in [false, true] {
        if in_body {
            focus(cx, &body);
        } else {
            focus(cx, &title);
        }
        host.take();
        // Neither merges, which wants its button pressed, nor commits.
        cx.simulate_keystrokes(SEND);
        assert_eq!(posted(cx, &host), Vec::<String>::new());
        assert_eq!(section(&workspace, cx), Section::PullRequests);
        assert_eq!(commits(&local), ["Start"]);
        assert!(view.read_with(cx, |view, _| view.merge_message().is_some()));
    }
}

#[gpui_kit::test]
fn the_send_key_opens_the_pull_request_the_sheet_holds(cx: &mut TestAppContext) {
    let host = host();
    let created = pull(8, "feature/new", "ada/engine", false);
    host.answer_writes("/repos/ada/engine/pulls", created.clone());
    let (workspace, _view, cx, _dir) = open_on_a_pushed_branch(cx, &host);
    cx.dispatch_action(commands::CreatePullRequest);
    settle(cx);
    let sheet = workspace
        .read_with(cx, |w, _| w.create_pull_sheet().cloned())
        .expect("the sheet opens");
    let title = sheet.read_with(cx, |sheet, _| sheet.title_input().clone());
    focus(cx, &title);
    // Without a title Create can't be pressed, and neither does the key.
    cx.update(|window, cx| title.update(cx, |input, cx| input.set_value("", window, cx)));
    settle(cx);
    assert!(!sheet.read_with(cx, crate::create_pull_sheet::CreatePullSheet::can_submit));
    host.take();
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), Vec::<String>::new());
    assert_eq!(section(&workspace, cx), Section::PullRequests);
    assert!(workspace.read_with(cx, |w, _| w.create_pull_sheet().is_some()));
    // With one, it opens the pull request, as Create does. Before, it
    // was the app's Commit.
    cx.simulate_input("New thing");
    settle(cx);
    assert!(sheet.read_with(cx, crate::create_pull_sheet::CreatePullSheet::can_submit));
    cx.simulate_keystrokes(SEND);
    let posted = posted(cx, &host);
    assert!(posted.contains(&"POST /pulls".to_owned()), "{posted:?}");
    assert_eq!(section(&workspace, cx), Section::PullRequests);
}

#[gpui_kit::test]
fn the_send_key_opens_the_issue_the_sheet_holds(cx: &mut TestAppContext) {
    let host = host();
    host.answer_writes(
        "/repos/ada/engine/issues",
        r#"{"number":12,"title":"Crash","body":"","user":{"login":"ada"},"state":"open","labels":[],"created_at":"2026-11-12T10:00:00Z","updated_at":"2026-11-12T10:00:00Z","html_url":"https://github.com/ada/engine/issues/12"}"#
            .to_owned(),
    );
    let (workspace, _view, cx, _dir) = open(cx, &host);
    cx.dispatch_action(commands::NewIssue);
    settle(cx);
    let sheet = workspace
        .read_with(cx, |w, _| w.new_issue_sheet().cloned())
        .expect("the sheet opens");
    let title = sheet.read_with(cx, |sheet, _| sheet.title_input().clone());
    focus(cx, &title);
    assert!(!sheet.read_with(cx, crate::new_issue_sheet::NewIssueSheet::can_submit));
    host.take();
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), Vec::<String>::new());
    assert_eq!(section(&workspace, cx), Section::Issues);
    cx.simulate_input("Crash");
    settle(cx);
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), ["POST /issues"]);
    assert_eq!(section(&workspace, cx), Section::Issues);
}

#[gpui_kit::test]
fn the_send_key_in_a_deployments_comment_does_nothing(cx: &mut TestAppContext) {
    let host = super::open_screens::runs_host();
    host.set(
        "/actions/runs?",
        r#"{"total_count":1,"workflow_runs":[
  {"id":12,"name":"Deploy","display_title":"Ship 2.0","head_branch":"main","head_sha":"abc123",
   "event":"push","status":"waiting","conclusion":null,"created_at":"2026-12-02T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/12","actor":{"login":"grace"}}]}"#
            .to_owned(),
    );
    host.set(
        "/pending_deployments",
        r#"[{"environment":{"id":161171787,"name":"production"},"wait_timer":0,
  "current_user_can_approve":true,"reviewers":[{"type":"Team","reviewer":{"name":"Ops","slug":"ops"}}]}]"#
            .to_owned(),
    );
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    let local = stage_a_file(&workspace, cx, &dir);
    write_commit_message(&workspace, cx, "Add new");
    cx.dispatch_action(commands::ShowRuns);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
    let comment = view.read_with(cx, |view, _| view.approval_comment().cloned().unwrap());
    focus(cx, &comment);
    cx.simulate_input("Ship it");
    settle(cx);
    host.take();
    // Before, the key was Commit's: it left for Changes and committed.
    cx.simulate_keystrokes(SEND);
    assert_eq!(posted(cx, &host), Vec::<String>::new());
    assert_eq!(section(&workspace, cx), Section::Runs);
    assert_eq!(commits(&local), ["Start"]);
}

/// The number of the item selected in the list.
fn selected(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Option<u64> {
    view.read_with(cx, |view, _| view.selected().map(|item| item.number))
}

#[gpui_kit::test]
fn the_arrow_keys_move_through_the_list(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, _dir) = open(cx, &host);
    // The keyboard starts away from the list,
    cx.update(|window, cx| {
        let handle = workspace.read(cx).focus.clone();
        window.focus(&handle, cx);
    });
    settle(cx);
    let focused =
        |cx: &mut VisualTestContext| cx.update(|window, cx| view.read(cx).list_focused(window));
    assert!(!focused(cx));
    // and a click on a row gives the list the keyboard.
    let row = cx.debug_bounds("hosted.row.1").unwrap();
    cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
    settle(cx);
    assert!(focused(cx));
    assert_eq!(selected(&view, cx), Some(1));
    // Before, no key moved the selection: only clicks did.
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(2));
    // The last row: it stays.
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(2));
    cx.simulate_keystrokes("up");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(1));
    cx.simulate_keystrokes("end");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(2));
    cx.simulate_keystrokes("home");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(1));
}

#[gpui_kit::test]
fn a_held_arrow_key_reads_only_where_it_stops(cx: &mut TestAppContext) {
    use crate::list_keys::{ListMove, SETTLE};
    let host = host();
    host.set(
        "/repos/ada/engine/pulls?",
        format!(
            "[{},{},{}]",
            pull(1, "feature", "ada/engine", false),
            pull(2, "other", "ada/engine", false),
            pull(3, "third", "ada/engine", false)
        ),
    );
    host.set("/pulls/3", pull(3, "third", "ada/engine", false));
    let (_workspace, view, cx, _dir) = open(cx, &host);
    view.update(cx, HostedView::reload);
    seen(cx, &host);
    assert_eq!(selected(&view, cx), Some(1));
    // ↓ held down passes #2 and stops on #3: nothing is asked about
    // either while the key repeats,
    view.update(cx, |view, cx| {
        view.move_selection(ListMove::Down, true, cx);
    });
    assert_eq!(seen(cx, &host), Vec::<String>::new());
    view.update(cx, |view, cx| {
        view.move_selection(ListMove::Down, true, cx);
    });
    assert_eq!(seen(cx, &host), Vec::<String>::new());
    assert_eq!(selected(&view, cx), Some(3));
    // and once it rests, only about #3.
    cx.executor().advance_clock(SETTLE);
    let asked = seen(cx, &host);
    assert!(
        asked
            .iter()
            .any(|asked| asked.contains("/issues/3/comments")),
        "{asked:?}"
    );
    assert!(
        !asked.iter().any(|asked| asked.contains("/issues/2/")),
        "{asked:?}"
    );
    // A key pressed once reads at once.
    view.update(cx, |view, cx| {
        view.move_selection(ListMove::Up, false, cx);
    });
    let asked = seen(cx, &host);
    assert!(
        asked
            .iter()
            .any(|asked| asked.contains("/issues/2/comments")),
        "{asked:?}"
    );
}

#[gpui_kit::test]
fn the_command_that_shows_the_list_gives_it_the_keyboard(cx: &mut TestAppContext) {
    let host = host();
    let (workspace, view, cx, _dir) = open(cx, &host);
    assert_eq!(selected(&view, cx), Some(1));
    // ⌘4, then ↓: no click needed.
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(2));
    // The keys are the list's only while it shows: on another screen
    // they move nothing here.
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    cx.simulate_keystrokes("up");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(2));
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::History
    );
    // Writing a comment, the arrows are the text's.
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_keystrokes("up");
    settle(cx);
    assert_eq!(selected(&view, cx), Some(2));
}
