//! Reviewing a pull request from start to finish: its review threads
//! wherever they show, the review bar over its files, and line comments
//! held back for a review across a push. Run against a fake of every
//! host where the host has a say, and a fake GitHub where only what is
//! kept on this Mac does.

use bonsai_providers::{ProviderKind, Verdict};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{ADDED_ROW, FILE, Fake, api, on_each_host, open_pulls};
use super::open_requests::{Host, asked, open_repository, settle};
use super::parity::{assert_no_error, seen};
use super::pull;
use super::threads::{open_files, write_on_row};
use crate::{
    commands,
    hosted::{DetailSection, Files, HostedView},
};

/// Where `kind` is asked for the comments on pull request 1's lines.
fn threads_path(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::GitHub => "/pulls/1/comments",
        ProviderKind::GitLab => "/merge_requests/1/discussions",
        ProviderKind::Bitbucket => "/pullrequests/1/comments",
        ProviderKind::Gitea => "/pulls/1/reviews",
        ProviderKind::AzureDevOps => "/pullRequests/1/threads",
    }
}

/// How many times `path` was asked for since the last look, once
/// everything started is done.
fn reads(cx: &mut VisualTestContext, fake: &Fake, kind: ProviderKind, path: &str) -> usize {
    settle(cx);
    asked(&fake.host.take(), api(kind))
        .iter()
        .filter(|asked| {
            asked
                .strip_prefix("GET ")
                .map(|url| url.trim_end_matches(" 304"))
                .is_some_and(|url| url.ends_with(path))
        })
        .count()
}

/// Whether line comment `at` of pull request 1 is drawn.
fn card_shows(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext, at: usize) -> bool {
    // By its thread too: Gitea's line comments have no id of their own.
    let (thread, id) = view.read_with(cx, |view, _| {
        let comment = &view.line_comments(1)[at];
        (comment.thread.clone(), comment.comment.id.clone())
    });
    let selector: &'static str =
        Box::leak(format!("hosted.line-comment.{thread}.{id}").into_boxed_str());
    cx.debug_bounds(selector).is_some()
}

/// The threads on a pull request's diff are read as it opens, with its
/// conversation. Before, they were read only once Files showed: a pull
/// request with a question waiting on a line looked untouched.
fn reads_the_threads_with_the_conversation(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| {
        let asked = world.start_thread("grace", Some(2), None, "Why 2?");
        world.reply(asked, "grace", "Spell it out");
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.section()),
        DetailSection::Conversation
    );
    let said: Vec<String> = view.read_with(cx, |view, _| {
        view.line_comments(1)
            .iter()
            .map(|comment| comment.comment.body.clone())
            .collect()
    });
    assert_eq!(said, ["Why 2?", "Spell it out"], "{kind:?}");
}
on_each_host!(reads_the_threads_with_the_conversation);

/// A host that goes on refusing the line comments is asked again later
/// and later, but no longer once the window has been behind others for
/// half an hour, as a conversation isn't. Before, it was asked every
/// five minutes for as long as Bonsai was left open.
fn line_comments_that_keep_failing_arent_read_once_long_behind(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let path = threads_path(kind);
    let fake = Fake::new(kind);
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    fake.host.fail(path, 100_000, 500, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert!(
        view.read_with(cx, |view, _| view.line_comments_stale(1).is_some()),
        "{kind:?}"
    );
    fake.host.take();
    // In front, it is asked again.
    let mut front = 0;
    for _ in 0..6 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(100));
        front += reads(cx, &fake, kind, path);
    }
    assert!(front >= 1, "{kind:?}: asked again in front");
    // Long behind other windows, not at all.
    cx.deactivate_window();
    settle(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_mins(31));
    reads(cx, &fake, kind, path);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(600));
    reads(cx, &fake, kind, path);
    let mut long_behind = 0;
    for _ in 0..12 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(600));
        long_behind += reads(cx, &fake, kind, path);
    }
    assert_eq!(long_behind, 0, "{kind:?}: asked while long behind");
    // Back in front, with the host mended: read, and the line goes.
    fake.host.recover();
    fake.host.take();
    cx.update(|window, _| window.activate_window());
    assert!(reads(cx, &fake, kind, path) >= 1, "{kind:?}: back in front");
    assert_eq!(
        view.read_with(cx, |view, _| view.line_comments_stale(1).map(str::to_owned)),
        None,
        "{kind:?}"
    );
}
on_each_host!(line_comments_that_keep_failing_arent_read_once_long_behind);

/// A file marked viewed folds its diff, but not a thread still open on
/// it. Before, a viewed file drew only its header: a question on its
/// lines was hidden with them.
fn a_viewed_file_keeps_its_unresolved_threads(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.start_thread("grace", Some(2), None, "Why 2?");
        let settled = world.start_thread("grace", Some(3), None, "Fine");
        world.resolve(settled, true);
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    assert!(card_shows(&view, cx, 0), "{kind:?}: under its line");
    view.update(cx, |view, cx| {
        let Some(Files::Loaded(files)) = view.files(1) else {
            panic!("the files are in");
        };
        let file = files[0].clone();
        // Well after both were written.
        view.mark_viewed(1, &file, true, 1_800_000_000, cx);
    });
    settle(cx);
    view.read_with(cx, |view, _| {
        let Some(Files::Loaded(files)) = view.files(1) else {
            panic!("the files are in");
        };
        assert!(view.is_viewed(1, &files[0]), "{kind:?}");
    });
    assert!(card_shows(&view, cx, 0), "{kind:?}: under the folded file");
    // The resolved one is folded away with the lines.
    assert!(view.read_with(cx, |view, _| view.line_comments(1)[1].resolved));
    assert!(!card_shows(&view, cx, 1), "{kind:?}");
}
on_each_host!(a_viewed_file_keeps_its_unresolved_threads);

/// A reply written in a resolved thread after its file was marked
/// viewed shows under the folded file. Before, it showed nowhere, and
/// nothing said the file had news.
fn a_viewed_file_shows_a_thread_written_in_since(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let mut settled = 0;
    fake.change(|world| {
        // Written at 10:01.
        settled = world.start_thread("grace", Some(2), None, "Why 2?");
        world.resolve(settled, true);
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    assert!(view.read_with(cx, |view, _| view.line_comments(1)[0].resolved));
    let name: &'static str =
        Box::leak(format!("hosted.thread.{}", fake.world().thread_name(settled)).into_boxed_str());
    assert!(cx.debug_bounds(name).is_some(), "{kind:?}: under its line");
    // Viewed half a minute later.
    let at = crate::hosted::parse_time("2026-11-13T10:01:30Z")
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap()
        .as_secs();
    view.update(cx, |view, cx| {
        let Some(Files::Loaded(files)) = view.files(1) else {
            panic!("the files are in");
        };
        let file = files[0].clone();
        view.mark_viewed(1, &file, true, at, cx);
    });
    settle(cx);
    assert!(cx.debug_bounds(name).is_none(), "{kind:?}: folded away");
    // Grace writes in it again, at 10:02.
    fake.change(|world| {
        world.reply(settled, "grace", "One more thing");
    });
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    view.read_with(cx, |view, _| {
        let Some(Files::Loaded(files)) = view.files(1) else {
            panic!("the files are in");
        };
        assert!(view.is_viewed(1, &files[0]), "{kind:?}: still viewed");
        assert_eq!(view.line_comments(1).len(), 2, "{kind:?}");
    });
    assert!(cx.debug_bounds(name).is_some(), "{kind:?}: back in view");
}
on_each_host!(a_viewed_file_shows_a_thread_written_in_since);

/// The conversation lists each thread on the diff where it started:
/// its file and line, how it begins, its replies and whether it is
/// resolved. One picked there shows in Files, as do the unresolved
/// ones in turn from the count over the files. Before, the
/// conversation showed no sign of them.
fn the_conversation_lists_the_threads(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let mut ids = (0, 0, 0);
    fake.change(|world| {
        let asked = world.start_thread("grace", Some(3), None, "Why three?");
        world.reply(asked, "grace", "Spell it out");
        let kept = world.start_thread("grace", None, Some(2), "Keep this line");
        world.resolve(kept, true);
        let first = world.start_thread("grace", Some(2), None, "Why 2?");
        ids = (asked, kept, first);
    });
    let world = fake.world();
    let (asked, kept, first) = (
        world.thread_name(ids.0),
        world.thread_name(ids.1),
        world.thread_name(ids.2),
    );
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let listed = view.read_with(cx, |view, _| view.review_threads(1));
    let shown: Vec<_> = listed
        .iter()
        .map(|thread| {
            (
                thread.thread.as_str(),
                thread.path.as_str(),
                thread.lines.as_str(),
                thread.first.as_str(),
                thread.replies,
                thread.resolved,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            (asked.as_str(), FILE, "line 3", "Why three?", 1, false),
            (kept.as_str(), FILE, "old line 2", "Keep this line", 0, true),
            (first.as_str(), FILE, "line 2", "Why 2?", 0, false),
        ],
        "{kind:?}"
    );
    // Each is a row of the conversation.
    for thread in [&asked, &kept, &first] {
        let row: &'static str =
            Box::leak(format!("hosted.conversation.thread.{thread}").into_boxed_str());
        assert!(cx.debug_bounds(row).is_some(), "{kind:?}: {row}");
    }
    // The unresolved ones, as Files shows them from its top.
    let open = vec![first.clone(), asked.clone()];
    assert_eq!(
        view.read_with(cx, |view, _| view.unresolved_threads(1)),
        open,
        "{kind:?}"
    );
    // Picked in the conversation, a thread shows in Files, marked.
    view.update(cx, |view, cx| view.show_thread(&asked, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.section(),
            view.focused_thread().map(str::to_owned)
        )),
        (DetailSection::Files, Some(asked.clone())),
        "{kind:?}"
    );
    assert!(card_shows(&view, cx, 0), "{kind:?}");
    assert!(
        cx.debug_bounds("hosted.threads.unresolved").is_some(),
        "{kind:?}"
    );
    // Next goes around to the first, Previous back.
    view.update(cx, |view, cx| view.show_unresolved(true, cx));
    assert_eq!(
        view.read_with(cx, |view, _| view.focused_thread().map(str::to_owned)),
        Some(open[0].clone()),
        "{kind:?}"
    );
    view.update(cx, |view, cx| view.show_unresolved(false, cx));
    assert_eq!(
        view.read_with(cx, |view, _| view.focused_thread().map(str::to_owned)),
        Some(asked.clone()),
        "{kind:?}"
    );
    // A resolved one picked is unfolded under its line.
    view.update(cx, |view, cx| view.show_thread(&kept, cx));
    settle(cx);
    assert!(card_shows(&view, cx, 2), "{kind:?}");
    // Nothing was read for any of it but once: the threads came with
    // the conversation.
    fake.host.take();
    view.update(cx, |view, cx| {
        view.show_section(DetailSection::Conversation, cx);
    });
    settle(cx);
    view.update(cx, |view, cx| view.show_thread(&first, cx));
    settle(cx);
    assert_eq!(
        reads(cx, &fake, kind, threads_path(kind)),
        0,
        "{kind:?}: read again"
    );
}
on_each_host!(the_conversation_lists_the_threads);

/// "N conversations are unresolved" leads to the first of them.
/// Before, the line had nothing to press.
#[gpui_kit::test]
fn the_unresolved_blocker_shows_the_first_thread(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    let mut first = 0;
    fake.change(|world| {
        world.requires_resolved_threads = true;
        let settled = world.start_thread("grace", Some(3), None, "Fine");
        world.resolve(settled, true);
        first = world.start_thread("grace", Some(2), None, "Why 2?");
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| {
            view.merge_readiness(1)
                .map(|readiness| readiness.blockers.clone())
        }),
        Some(vec![
            bonsai_providers::MergeBlocker::UnresolvedConversations(Some(1))
        ])
    );
    assert!(cx.debug_bounds("hosted.blockers.unresolved").is_some());
    view.update(cx, HostedView::show_first_unresolved);
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.section(),
            view.focused_thread().map(str::to_owned)
        )),
        (DetailSection::Files, Some(first.to_string()))
    );
    assert!(card_shows(&view, cx, 1));
}

/// A thread on a file the pull request no longer changes still shows,
/// under the files. Before, it was drawn nowhere.
fn a_thread_on_a_file_no_longer_changed_shows(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.start_thread_in("src/gone.rs", "grace", Some(2), None, "Why this file?");
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let paths: Vec<String> = view.read_with(cx, |view, _| {
        view.line_comments(1)
            .iter()
            .map(|comment| comment.path.clone())
            .collect()
    });
    assert_eq!(paths, ["src/gone.rs"], "{kind:?}");
    assert!(card_shows(&view, cx, 0), "{kind:?}");
}
on_each_host!(a_thread_on_a_file_no_longer_changed_shows);

/// Files has a review bar for an open pull request whether or not line
/// comments wait in it. Before, Approve and Request Changes were only
/// under the conversation.
fn files_has_a_review_bar(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (_view, cx, _dir) = open_files(cx, kind, &fake);
    assert!(cx.debug_bounds("hosted.review.bar").is_some(), "{kind:?}");
}
on_each_host!(files_has_a_review_bar);

/// What Files' review bar sends is what was written there: its summary
/// and the line comments waiting. Before, it sent whatever was
/// half-written in the conversation's box, which Files doesn't show, and
/// emptied that box.
fn the_files_review_doesnt_send_the_comment_being_written(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let fake = Fake::new(kind);
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    let summary = view.read_with(cx, |view, _| view.review_summary().cloned().unwrap());
    cx.update(|window, cx| {
        composer.update(cx, |input, cx| {
            input.set_value("Half a thought", window, cx);
        });
        summary.update(cx, |input, cx| {
            input.set_value("Looks right", window, cx);
        });
    });
    settle(cx);
    // A line comment goes with it, where the fake takes a review's.
    let with_line = matches!(
        kind,
        ProviderKind::Bitbucket | ProviderKind::Gitea | ProviderKind::AzureDevOps
    );
    if with_line {
        write_on_row(&view, cx, kind, ADDED_ROW, "Why 2?");
        view.update_in(cx, HostedView::add_to_review);
        settle(cx);
        assert_eq!(view.read_with(cx, |view, _| view.drafts(1).len()), 1);
    }
    fake.host.take();
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    let sent = fake.host.take();
    assert_no_error(&view, cx);
    assert!(
        sent.iter().any(|sent| sent.sent("Looks right")),
        "{kind:?}: {sent:?}"
    );
    assert!(
        !sent.iter().any(|sent| sent.sent("Half a thought")),
        "{kind:?}: {sent:?}"
    );
    if with_line {
        let world = fake.world();
        assert_eq!(world.threads.len(), 1, "{kind:?}: {sent:?}");
        assert_eq!(world.threads[0].said(), [("ada", "Why 2?")]);
        assert_eq!(view.read_with(cx, |view, _| view.drafts(1).len()), 0);
    }
    // The comment being written is still being written, and the
    // summary is sent.
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        "Half a thought"
    );
    assert_eq!(
        summary.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
}
on_each_host!(the_files_review_doesnt_send_the_comment_being_written);

/// Approving a pull request whose head commit the host didn't say gives
/// a reason. Before, Approve did nothing at all.
#[gpui_kit::test]
fn approving_without_a_head_commit_says_why(cx: &mut TestAppContext) {
    let kind = ProviderKind::Bitbucket;
    let fake = Fake::new(kind);
    let headless =
        super::hosts::pull(kind, "open").replace(r#""commit":{"hash":"abc1"}"#, r#""commit":null"#);
    assert!(headless.contains(r#""commit":null"#));
    fake.host.set(
        "/pullrequests?",
        super::hosts::list(kind, std::slice::from_ref(&headless)),
    );
    fake.host.set("/pullrequests/1", headless);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().and_then(|item| item
            .pull
            .as_ref()?
            .head_sha
            .clone())),
        None
    );
    fake.host.take();
    view.update_in(cx, |view, window, cx| {
        view.review(Verdict::Approve, window, cx);
    });
    let sent = seen(cx, kind, &fake.host);
    assert!(!fake.world().approved, "{sent:?}");
    let why = view.read_with(cx, |view, _| view.action_error(1).map(str::to_owned));
    assert!(
        why.as_deref()
            .is_some_and(|why| why.contains("head commit")),
        "{why:?}: {sent:?}"
    );
}

const REMOTE: &str = "https://github.com/ada/engine.git";

/// `src/long.rs` as pull request 1 first changes it: a line added after
/// the first of four.
const LONG: &str = "@@ -1,4 +1,5 @@\n one\n+two\n three\n four\n five";
/// And after a push: another line added at the top, and the added line
/// rewritten. `three` is the same line, one further down.
const LONG_PUSHED: &str = "@@ -1,4 +1,6 @@\n+zero\n one\n+2\n three\n four\n five";

/// Pull request 1's two files as GitHub lists them, the second with
/// `long` as its diff.
fn two_files(long: &str) -> String {
    let long = serde_json::Value::String(long.to_owned());
    format!(
        r#"[{{"filename":"src/short.rs","status":"modified","additions":1,"deletions":1,"patch":"@@ -1 +1 @@\n-a\n+b"}},{{"filename":"src/long.rs","status":"modified","additions":1,"deletions":0,"patch":{long}}}]"#
    )
}

/// A fake GitHub whose pull request 1 changes two files.
fn pushed_host() -> std::sync::Arc<Host> {
    Host::new(vec![
        (
            "/repos/ada/engine/pulls?",
            format!("[{}]", pull(1, "feature", "ada/engine", false)),
        ),
        ("/pulls/1", pull(1, "feature", "ada/engine", false)),
        ("/pulls/1/files", two_files(LONG)),
        (
            "/check-runs",
            r#"{"total_count":0,"check_runs":[]}"#.to_owned(),
        ),
        (
            "/repos/ada/engine",
            r#"{"delete_branch_on_merge":false}"#.to_owned(),
        ),
        ("/graphql", r#"{"data":{}}"#.to_owned()),
    ])
}

/// Someone pushes to pull request 1: its head moves to `abc9`, and
/// `src/long.rs` changes with it.
fn push(host: &Host) {
    let moved = pull(1, "feature", "ada/engine", false)
        .replace("abc1", "abc9")
        .replace("2026-11-12T09:00:00Z", "2026-11-12T12:00:00Z");
    host.set("/repos/ada/engine/pulls?", format!("[{moved}]"));
    host.set("/pulls/1", moved);
    host.set("/pulls/1/files", two_files(LONG_PUSHED));
}

/// Holds `words` back for a review, on row `row` of `path`'s diff.
fn hold(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
    path: &str,
    row: usize,
    words: &str,
) {
    view.update(cx, |view, cx| view.select_lines(path, row, row, cx));
    let composer = view.read_with(cx, |view, _| view.line_composer().cloned().unwrap());
    cx.update(|window, cx| {
        composer.update(cx, |input, cx| input.set_value(words, window, cx));
    });
    view.update_in(cx, HostedView::add_to_review);
    settle(cx);
}

/// A push doesn't strand the line comments waiting in a review: one on
/// a file the push left alone is still sent, and so is one whose line
/// only moved. One whose line was rewritten stays behind, marked.
/// Before, any push made every pending comment unsendable.
#[gpui_kit::test]
fn a_push_keeps_pending_comments_whose_lines_it_left_alone(cx: &mut TestAppContext) {
    let host = pushed_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    // On the untouched file, on `three`, and on the line the push
    // rewrites.
    hold(&view, cx, "src/short.rs", 2, "Why b?");
    hold(&view, cx, "src/long.rs", 3, "Keep three");
    hold(&view, cx, "src/long.rs", 2, "Spell it out");
    let lines = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.drafts(1)
                .iter()
                .map(|held| {
                    (
                        held.draft.body.clone(),
                        held.draft.target.new_line,
                        view.is_stale_draft(1, held),
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        lines(cx),
        [
            ("Why b?".to_owned(), Some(1), false),
            ("Keep three".to_owned(), Some(3), false),
            ("Spell it out".to_owned(), Some(2), false),
        ]
    );
    // Files needn't show for it: the conversation's Approve sends them
    // too.
    view.update(cx, |view, cx| {
        view.show_section(DetailSection::Conversation, cx);
    });
    settle(cx);
    push(&host);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        lines(cx),
        [
            // Its file is as it was.
            ("Why b?".to_owned(), Some(1), false),
            // Its line is one further down.
            ("Keep three".to_owned(), Some(4), false),
            // Its line is gone.
            ("Spell it out".to_owned(), Some(2), true),
        ]
    );
    // The one left behind is moved by hand, to the line that says `2`
    // now, and all three are sent on the new head.
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert!(cx.debug_bounds("hosted.review.stale").is_some());
    view.update(cx, |view, cx| view.move_draft(Some(2), cx));
    settle(cx);
    assert!(cx.debug_bounds("hosted.review.moving").is_some());
    view.update(cx, |view, cx| view.select_lines("src/long.rs", 3, 3, cx));
    settle(cx);
    assert_eq!(lines(cx)[2], ("Spell it out".to_owned(), Some(3), false));
    assert_eq!(view.read_with(cx, |view, _| view.moving_draft(1)), None);
    assert!(!view.read_with(cx, |view, _| view.has_line_box()));
    assert!(cx.debug_bounds("hosted.review.stale").is_none());
    host.take();
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    let sent = host.take();
    let review = sent
        .iter()
        .find(|sent| sent.url().ends_with("/pulls/1/reviews") && sent.sent("comments"))
        .unwrap_or_else(|| panic!("a review is sent: {sent:?}"));
    for words in ["abc9", "Why b?", "Keep three", "Spell it out"] {
        assert!(review.sent(words), "{words}: {review:?}");
    }
    assert_eq!(
        view.read_with(cx, |view, _| view.action_error(1).map(str::to_owned)),
        None
    );
    assert_eq!(lines(cx), []);
}
