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
    pushed_host_with(LONG)
}

/// A fake GitHub whose pull request 1 changes two files, the second
/// with `long` as its diff.
fn pushed_host_with(long: &str) -> std::sync::Arc<Host> {
    let host = pushed_host_of();
    host.set("/pulls/1/files", two_files(long));
    host
}

fn pushed_host_of() -> std::sync::Arc<Host> {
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
    push_with(host, LONG_PUSHED);
}

/// [`push`], with `long` as what `src/long.rs`'s diff is after it.
fn push_with(host: &Host, long: &str) {
    let moved = pull(1, "feature", "ada/engine", false)
        .replace("abc1", "abc9")
        .replace("2026-11-12T09:00:00Z", "2026-11-12T12:00:00Z");
    host.set("/repos/ada/engine/pulls?", format!("[{moved}]"));
    host.set("/pulls/1", moved);
    host.set("/pulls/1/files", two_files(long));
}

/// Opens pull request 1 of `host`'s Files.
fn open_pushed<'a>(
    cx: &'a mut TestAppContext,
    host: &std::sync::Arc<Host>,
) -> (
    gpui_kit::Entity<HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    (view, cx, dir)
}

/// The line comments held back on pull request 1: what each says, its
/// new line, and whether it stays behind as written on an older commit.
fn held_lines(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, Option<u32>, bool)> {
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
            .collect()
    })
}

/// What a review of pull request 1 would send of them.
fn sendable(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.current_drafts(1)
            .into_iter()
            .map(|draft| draft.body)
            .collect()
    })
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
    // The line above `three` was rewritten, so its comment waits to be
    // checked where it went: only the one on the untouched file is
    // sent as it is.
    assert_eq!(sendable(&view, cx), ["Why b?"]);
    assert_eq!(
        view.read_with(cx, |view, _| {
            view.drafts(1)
                .iter()
                .map(|held| view.awaits_check(1, held))
                .collect::<Vec<_>>()
        }),
        [false, true, false]
    );
    // The one left behind is moved by hand, to the line that says `2`
    // now, and all three are sent on the new head.
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert!(cx.debug_bounds("hosted.review.stale").is_some());
    assert!(cx.debug_bounds("hosted.review.check").is_some());
    // Kept where it went: it is sent with the rest.
    view.update(cx, |view, cx| view.confirm_draft(1, 1, cx));
    settle(cx);
    assert!(cx.debug_bounds("hosted.review.check").is_none());
    assert_eq!(sendable(&view, cx), ["Why b?", "Keep three"]);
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

/// A closing brace reads the same after every function. A comment on
/// one of several such lines doesn't follow the only one a push left:
/// that is another function's. Before, it was put there and sent, as
/// the line's text was looked for in the new diff alone.
#[gpui_kit::test]
fn a_pending_comment_doesnt_follow_a_line_that_read_the_same_elsewhere(cx: &mut TestAppContext) {
    let was = "@@ -1,5 +1,6 @@\n fn a() {\n }\n+fn b() {\n }\n fn c() {\n }";
    let now = "@@ -1,3 +1,4 @@\n+use x;\n fn c() {\n }\n mod more;";
    let host = pushed_host_with(was);
    let (view, cx, _dir) = open_pushed(cx, &host);
    // On the brace that closes `a`.
    hold(&view, cx, "src/long.rs", 2, "Why empty?");
    assert_eq!(
        held_lines(&view, cx),
        [("Why empty?".to_owned(), Some(2), false)]
    );
    push_with(&host, now);
    view.update(cx, HostedView::reload);
    settle(cx);
    // Not on line 3, which closes `c`.
    assert_eq!(
        held_lines(&view, cx),
        [("Why empty?".to_owned(), Some(2), true)]
    );
    assert_eq!(sendable(&view, cx), Vec::<String>::new());
}

/// A push takes out the added line a comment waits on, and adds one
/// that reads the same somewhere else: the comment stays behind.
/// Before, it followed the twin, among lines it was never written
/// about.
#[gpui_kit::test]
fn a_pending_comment_doesnt_follow_a_twin_added_elsewhere(cx: &mut TestAppContext) {
    let was = "@@ -1,4 +1,5 @@\n one\n+let x = 1;\n three\n four\n five";
    let now = "@@ -7,3 +7,4 @@\n seven\n eight\n+let x = 1;\n nine";
    let host = pushed_host_with(was);
    let (view, cx, _dir) = open_pushed(cx, &host);
    hold(&view, cx, "src/long.rs", 2, "Why 1?");
    push_with(&host, now);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        held_lines(&view, cx),
        [("Why 1?".to_owned(), Some(2), true)]
    );
    assert_eq!(sendable(&view, cx), Vec::<String>::new());
}

/// A comment whose line a push moved, with a line beside it rewritten,
/// goes with its line but isn't sent before its place is confirmed.
/// One whose line moved with everything around it as it was is sent as
/// it is.
#[gpui_kit::test]
fn a_pending_comment_that_moved_among_changed_lines_waits_to_be_checked(cx: &mut TestAppContext) {
    let host = pushed_host();
    let (view, cx, _dir) = open_pushed(cx, &host);
    // `three` has `+two` above it, which the push rewrites; `five` has
    // `three` and `four` above it, which it leaves alone.
    hold(&view, cx, "src/long.rs", 3, "Keep three");
    hold(&view, cx, "src/long.rs", 5, "And five");
    push(&host);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        held_lines(&view, cx),
        [
            ("Keep three".to_owned(), Some(4), false),
            ("And five".to_owned(), Some(6), false),
        ]
    );
    assert_eq!(sendable(&view, cx), ["And five"]);
    // It says so under its line, and in the bar over the files.
    let moved = view.read_with(cx, |view, _| view.drafts(1)[0].clone());
    assert!(view.read_with(cx, |view, _| view.awaits_check(1, &moved)));
    assert!(cx.debug_bounds("hosted.review.check").is_some());
    // A review now goes without it, and it stays.
    host.take();
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    let sent = host.take();
    assert!(
        sent.iter().any(|sent| sent.sent("And five"))
            && !sent.iter().any(|sent| sent.sent("Keep three")),
        "{sent:?}"
    );
    assert_eq!(
        held_lines(&view, cx),
        [("Keep three".to_owned(), Some(4), false)]
    );
    // With nothing else to send, the review says why it sends nothing.
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    let why = view.read_with(cx, |view, _| view.action_error(1).map(str::to_owned));
    assert!(
        why.as_deref()
            .is_some_and(|why| why.contains("wait to be checked")),
        "{why:?}"
    );
    // Kept here, it is sent.
    view.update(cx, |view, cx| view.confirm_draft(1, 0, cx));
    assert_eq!(sendable(&view, cx), ["Keep three"]);
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    let sent = host.take();
    assert!(sent.iter().any(|sent| sent.sent("Keep three")), "{sent:?}");
    assert_eq!(held_lines(&view, cx), []);
}

/// The head moves while a review is being sent: the comments it sent
/// leave the review all the same. Before, a comment was looked for as
/// it was when the review started, and one a push had since tied to the
/// new head was not found: it stayed, to be posted a second time.
#[gpui_kit::test]
fn a_push_during_a_review_doesnt_keep_what_it_sent(cx: &mut TestAppContext) {
    let host = pushed_host();
    let (view, cx, _dir) = open_pushed(cx, &host);
    hold(&view, cx, "src/short.rs", 2, "Why b?");
    host.take();
    // The review is on its way, and slow.
    let answer = host.hold_once("/pulls/1/reviews");
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    assert_eq!(held_lines(&view, cx).len(), 1, "still being sent");
    push(&host);
    view.update(cx, HostedView::reload);
    settle(cx);
    answer.send(()).unwrap();
    settle(cx);
    let sent = host.take();
    assert_eq!(
        sent.iter()
            .filter(|sent| sent.url().ends_with("/pulls/1/reviews") && sent.sent("Why b?"))
            .count(),
        1,
        "{sent:?}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.action_error(1).map(str::to_owned)),
        None
    );
    assert_eq!(held_lines(&view, cx), [], "sent, so out of the review");
}

/// Move to… moves the comment it was pressed on, also once a review
/// sent meanwhile has taken another out of the list above it. Before,
/// the comment to move was kept by its place in the list, and the next
/// line picked took the one after it.
#[gpui_kit::test]
fn move_to_moves_the_comment_it_was_pressed_on(cx: &mut TestAppContext) {
    let host = pushed_host();
    let (view, cx, _dir) = open_pushed(cx, &host);
    hold(&view, cx, "src/short.rs", 2, "Why b?");
    hold(&view, cx, "src/long.rs", 2, "Spell it out");
    // On two lines: one on several never follows them.
    view.update(cx, |view, cx| view.select_lines("src/long.rs", 4, 5, cx));
    let composer = view.read_with(cx, |view, _| view.line_composer().cloned().unwrap());
    cx.update(|window, cx| {
        composer.update(cx, |input, cx| input.set_value("These two", window, cx));
    });
    view.update_in(cx, HostedView::add_to_review);
    settle(cx);
    push(&host);
    view.update(cx, HostedView::reload);
    settle(cx);
    let stale: Vec<bool> = held_lines(&view, cx).iter().map(|held| held.2).collect();
    assert_eq!(stale, [false, true, true]);
    // "Spell it out" is to be moved; the review sends "Why b?" first.
    view.update(cx, |view, cx| view.move_draft(Some(1), cx));
    view.update_in(cx, |view, window, cx| {
        view.review_from_files(None, window, cx);
    });
    settle(cx);
    assert_eq!(held_lines(&view, cx).len(), 2);
    view.update(cx, |view, cx| view.select_lines("src/long.rs", 3, 3, cx));
    settle(cx);
    assert_eq!(
        held_lines(&view, cx),
        [
            ("Spell it out".to_owned(), Some(3), false),
            ("These two".to_owned(), Some(5), true),
        ]
    );
}

/// A pull request listed without its head commit is asked for it as a
/// review is sent. A line comment written on another commit than the
/// one answered stays behind. Before, every one was sent against the
/// commit just read, whatever its lines held by then.
#[gpui_kit::test]
fn a_review_without_a_listed_head_leaves_older_comments_behind(cx: &mut TestAppContext) {
    let kind = ProviderKind::Bitbucket;
    let fake = Fake::new(kind);
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    write_on_row(&view, cx, kind, ADDED_ROW, "Why 2?");
    view.update_in(cx, HostedView::add_to_review);
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.drafts(1).len()), 1);
    // Listed without its head from now on, which has moved.
    let listed =
        super::hosts::pull(kind, "open").replace(r#""commit":{"hash":"abc1"}"#, r#""commit":null"#);
    assert!(listed.contains(r#""commit":null"#));
    fake.host.set(
        "/pullrequests?",
        super::hosts::list(kind, std::slice::from_ref(&listed)),
    );
    fake.host.set(
        "/pullrequests/1",
        super::hosts::pull(kind, "open").replace(r#""hash":"abc1""#, r#""hash":"abc9""#),
    );
    view.update(cx, HostedView::reload);
    settle(cx);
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
        view.review_from_files(Some(Verdict::Approve), window, cx);
    });
    let sent = seen(cx, kind, &fake.host);
    assert_eq!(fake.world().threads.len(), 0, "{sent:?}");
    assert_eq!(view.read_with(cx, |view, _| view.drafts(1).len()), 1);
    let why = view.read_with(cx, |view, _| view.action_error(1).map(str::to_owned));
    assert!(
        why.as_deref()
            .is_some_and(|why| why.contains("older commit")),
        "{why:?}: {sent:?}"
    );
}

/// When the head commit can't be read as a review is sent, the reason
/// given is the host's. Before, any failure read as "head commit isn't
/// known".
#[gpui_kit::test]
fn a_review_says_why_the_head_commit_couldnt_be_read(cx: &mut TestAppContext) {
    let kind = ProviderKind::Bitbucket;
    let fake = Fake::new(kind);
    let headless =
        super::hosts::pull(kind, "open").replace(r#""commit":{"hash":"abc1"}"#, r#""commit":null"#);
    fake.host.set(
        "/pullrequests?",
        super::hosts::list(kind, std::slice::from_ref(&headless)),
    );
    fake.host.set("/pullrequests/1", headless);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    settle(cx);
    fake.host.take();
    fake.host.fail("/pullrequests/1", 1000, 503, &[]);
    view.update_in(cx, |view, window, cx| {
        view.review(Verdict::Approve, window, cx);
    });
    let sent = seen(cx, kind, &fake.host);
    assert!(!fake.world().approved, "{sent:?}");
    let why = view.read_with(cx, |view, _| view.action_error(1).map(str::to_owned));
    assert!(
        why.as_deref().is_some_and(|why| why.contains("503")),
        "{why:?}: {sent:?}"
    );
}

/// A line comment kept before comments were tied to their lines can't
/// follow anything, so a new head has no files read for it while they
/// don't show. Before, every changed file was read all the same.
#[gpui_kit::test]
fn files_arent_read_for_a_pending_comment_that_cant_follow_its_line(cx: &mut TestAppContext) {
    let host = pushed_host();
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    let root = dir.path().canonicalize().unwrap();
    let file = crate::pending_comments::path(&crate::accounts::accounts_path(&root));
    std::fs::write(
        &file,
        r#"{"github.com/ada ada/engine pull#1":{"drafts":[{"target":{"path":"src/long.rs","old_path":null,"old_line":null,"new_line":3,"start":null},"body":"Keep three","head":"abc0"}],"saved":1}}"#,
    )
    .unwrap();
    host.take();
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    assert_eq!(
        held_lines(&view, cx),
        [("Keep three".to_owned(), Some(3), true)]
    );
    let sent = host.take();
    assert!(
        !sent
            .iter()
            .any(|sent| sent.url().contains("/pulls/1/files")),
        "{sent:?}"
    );
}

/// A pending comment moved to another line has the rows of the files
/// measured again: the one it left is shorter, the one it went to
/// taller. Before, a file's row was measured again only when the number
/// of pending comments changed, so a move left both at their old
/// heights.
#[gpui_kit::test]
fn moving_a_pending_comment_measures_the_files_rows_again(cx: &mut TestAppContext) {
    let host = pushed_host();
    let (view, cx, _dir) = open_pushed(cx, &host);
    hold(&view, cx, "src/long.rs", 2, "Spell it out");
    push(&host);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        held_lines(&view, cx),
        [("Spell it out".to_owned(), Some(2), true)]
    );
    view.update(cx, |view, cx| view.move_draft(Some(0), cx));
    settle(cx);
    let stamps = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| view.read(cx).detail_row_stamps(window, cx))
    };
    let before = stamps(cx);
    // To the other file.
    view.update(cx, |view, cx| view.select_lines("src/short.rs", 2, 2, cx));
    settle(cx);
    assert_eq!(held_lines(&view, cx).len(), 1, "moved, not added");
    let after = stamps(cx);
    assert_eq!(before.len(), after.len());
    // The head of the files, then a row for each of the two.
    assert_ne!(before[2..], after[2..]);
    assert!(
        before[2..]
            .iter()
            .zip(&after[2..])
            .all(|(was, now)| was != now)
    );
}

/// A review summary half-written on a pull request isn't offered on
/// another repository's pull request of the same number. Before, the
/// box over the files kept its text, and the number it was written for,
/// as the repository changed under it.
#[gpui_kit::test]
fn a_review_summary_isnt_carried_to_another_repository(cx: &mut TestAppContext) {
    let host = pushed_host();
    host.set(
        "/repos/ada/other/pulls?",
        format!("[{}]", pull(1, "feature", "ada/other", false)),
    );
    let (workspace, cx, dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let summary = view.read_with(cx, |view, _| view.review_summary().cloned().unwrap());
    cx.update(|window, cx| {
        summary.update(cx, |input, cx| {
            input.set_value("Looks right", window, cx);
        });
    });
    settle(cx);
    // The remote now names another repository, with its own pull
    // request 1.
    let local = dir.path().canonicalize().unwrap().join("engine");
    super::git(
        &local,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/ada/other.git",
        ],
    );
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, crate::repository::RepositoryModel::refresh);
    settle(cx);
    let sent = host.take();
    assert!(
        sent.iter()
            .any(|sent| sent.url().contains("/repos/ada/other/pulls?")),
        "the other repository is listed: {sent:?}"
    );
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(1)
    );
    assert!(cx.debug_bounds("hosted.review.bar").is_some());
    assert_eq!(
        summary.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
}

/// A diff of `lines` unchanged lines, `line 1` to `line N`.
fn plain_diff(lines: usize) -> String {
    let body: Vec<String> = (1..=lines).map(|n| format!(" line {n}")).collect();
    format!("@@ -1,{lines} +1,{lines} @@\n{}", body.join("\n"))
}

/// A fake GitHub whose pull request 1 changes `src/first.rs`, short
/// enough for one row of the pane, and `src/big.rs`, which takes
/// several, with threads on both: one far down the first, five long
/// ones at the top of the second and one under them, and one far down
/// it.
fn threaded_host() -> std::sync::Arc<Host> {
    let host = pushed_host_of();
    let file = |path: &str, lines: usize| {
        format!(
            r#"{{"filename":"{path}","status":"modified","additions":0,"deletions":0,"patch":{}}}"#,
            serde_json::Value::String(plain_diff(lines))
        )
    };
    host.set(
        "/pulls/1/files",
        format!("[{},{}]", file("src/first.rs", 39), file("src/big.rs", 200)),
    );
    let comment = |id: u32, path: &str, line: u32, body: &str| {
        format!(
            r#"{{"id":{id},"path":"{path}","line":{line},"side":"RIGHT","user":{{"login":"grace"}},"body":{},"created_at":"2026-11-13T10:{id:02}:00Z"}}"#,
            serde_json::Value::String(body.to_owned())
        )
    };
    let long = "A long thought\n\nover\n\nseveral\n\nparagraphs";
    let mut comments = vec![comment(1, "src/first.rs", 30, "Why here?")];
    comments.extend((2..=6).map(|n| comment(n, "src/big.rs", n, long)));
    comments.push(comment(7, "src/big.rs", 30, "And this?"));
    comments.push(comment(8, "src/big.rs", 100, "Far down"));
    host.set("/pulls/1/comments", format!("[{}]", comments.join(",")));
    host
}

/// How far under the top of the pane's rows the first comment of
/// `thread` is drawn.
fn under_the_top(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
    thread: &str,
) -> f32 {
    let id = view.read_with(cx, |view, _| {
        view.line_comments(1)
            .iter()
            .find(|comment| comment.thread == thread)
            .map(|comment| comment.comment.id.clone())
            .unwrap()
    });
    let selector: &'static str =
        Box::leak(format!("hosted.line-comment.{thread}.{id}").into_boxed_str());
    let card = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    let pane = cx.debug_bounds("hosted.detail.rows").unwrap();
    f32::from(card.top() - pane.top())
}

/// The thread of pull request 1 that starts with `words`.
fn thread_saying(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
    words: &str,
) -> String {
    view.read_with(cx, |view, _| {
        view.review_threads(1)
            .into_iter()
            .find(|thread| thread.first == words)
            .unwrap_or_else(|| panic!("a thread says {words}"))
            .thread
    })
}

/// A thread picked in the conversation is brought to the top of Files,
/// where it reads in its place: also far down a file short enough for
/// one row of the pane, and under other threads' cards. Before, the
/// first was left wherever its file's top put it, and the second as
/// far down as the cards above it are tall.
#[gpui_kit::test]
fn a_thread_shown_is_brought_to_the_top_of_the_pane(cx: &mut TestAppContext) {
    let host = threaded_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    for words in ["Why here?", "And this?", "Far down", "Why here?"] {
        let thread = thread_saying(&view, cx, words);
        view.update(cx, |view, cx| {
            view.show_section(DetailSection::Conversation, cx);
        });
        settle(cx);
        view.update(cx, |view, cx| view.show_thread(&thread, cx));
        settle(cx);
        let under = under_the_top(&view, cx, &thread);
        assert!(
            (0. ..=120.).contains(&under),
            "{words}: {under} under the top"
        );
    }
    // And from one to the next within Files.
    let thread = thread_saying(&view, cx, "And this?");
    view.update(cx, |view, cx| view.show_thread(&thread, cx));
    settle(cx);
    let under = under_the_top(&view, cx, &thread);
    assert!((0. ..=120.).contains(&under), "{under} under the top");
}

/// A thread far down a long diff is brought to the top of the pane
/// too: past line 400, where a file's diff used to stop, it is under
/// its own line, in the row of the pane that draws that line, and not
/// under the whole diff.
#[gpui_kit::test]
fn a_thread_far_down_a_long_diff_is_brought_to_the_top_of_the_pane(cx: &mut TestAppContext) {
    let host = threaded_host();
    let patch = serde_json::Value::String(plain_diff(900));
    host.set(
        "/pulls/1/files",
        format!(
            r#"[{{"filename":"src/big.rs","status":"modified","additions":0,"deletions":0,"patch":{patch}}}]"#
        ),
    );
    host.set(
        "/pulls/1/comments",
        r#"[{"id":1,"path":"src/big.rs","line":30,"side":"RIGHT","user":{"login":"grace"},"body":"Near the top","created_at":"2026-11-13T10:01:00Z"},
            {"id":2,"path":"src/big.rs","line":650,"side":"RIGHT","user":{"login":"grace"},"body":"Past the old end","created_at":"2026-11-13T10:02:00Z"}]"#
        .to_owned(),
    );
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    for words in ["Past the old end", "Near the top", "Past the old end"] {
        let thread = thread_saying(&view, cx, words);
        view.update(cx, |view, cx| view.show_thread(&thread, cx));
        settle(cx);
        let under = under_the_top(&view, cx, &thread);
        assert!(
            (0. ..=120.).contains(&under),
            "{words}: {under} under the top"
        );
    }
}

/// A thread asked for and then left for the conversation isn't jumped
/// to when Files is next opened. Before, the jump waited, and took the
/// pane there whenever Files next drew.
#[gpui_kit::test]
fn a_thread_jump_is_dropped_when_files_is_left(cx: &mut TestAppContext) {
    let host = threaded_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    let thread = thread_saying(&view, cx, "Far down");
    // Asked for, and left before Files drew.
    view.update(cx, |view, cx| {
        view.show_thread(&thread, cx);
        view.show_section(DetailSection::Conversation, cx);
    });
    settle(cx);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert!(matches!(
        view.read_with(cx, |view, _| view.files(1).cloned()),
        Some(Files::Loaded(_))
    ));
    assert_eq!(
        view.read_with(cx, |view, _| (view.detail_scroll().0, view.detail_offset())),
        (0, 0.)
    );
}

/// A thread asked for while the files can't be read isn't jumped to
/// when they are read later. Before, the jump waited for them, however
/// long, and took the pane from wherever it was by then.
#[gpui_kit::test]
fn a_thread_jump_is_dropped_when_the_files_fail(cx: &mut TestAppContext) {
    let host = threaded_host();
    let (workspace, cx, _dir, _) = open_repository(cx, REMOTE, false, &host);
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    let thread = thread_saying(&view, cx, "Far down");
    host.fail("/pulls/1/files", 1000, 500, &[]);
    view.update(cx, |view, cx| view.show_thread(&thread, cx));
    settle(cx);
    assert!(matches!(
        view.read_with(cx, |view, _| view.files(1).cloned()),
        Some(Files::Failed(_))
    ));
    host.recover();
    view.update(cx, HostedView::reload);
    settle(cx);
    assert!(matches!(
        view.read_with(cx, |view, _| view.files(1).cloned()),
        Some(Files::Loaded(_))
    ));
    assert_eq!(
        view.read_with(cx, |view, _| (view.detail_scroll().0, view.detail_offset())),
        (0, 0.)
    );
}

/// The conversation says when the threads it lists couldn't be read
/// again, and why: they are as they were last read. Before, only Files
/// said so, and the conversation listed old threads as if they were all
/// there are.
fn the_conversation_says_when_its_threads_werent_updated(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.start_thread("grace", Some(2), None, "Why 2?");
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert!(
        cx.debug_bounds("hosted.conversation.threads-stale")
            .is_none()
    );
    fake.host.fail(threads_path(kind), 1000, 502, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.section()),
        DetailSection::Conversation
    );
    let why = view.read_with(cx, |view, _| view.line_comments_stale(1).map(str::to_owned));
    assert!(
        why.as_deref().is_some_and(|why| why.contains("502")),
        "{kind:?}: {why:?}"
    );
    // The thread still lists, under the line that says so. Where the
    // conversation is read at the same place, one line says it for
    // both.
    assert_eq!(
        view.read_with(cx, |view, _| view.review_threads(1).len()),
        1
    );
    // (Gitea's reviews, failing here, hold both the reviews' messages
    // the conversation shows and the comments on the lines.)
    let shared = matches!(
        kind,
        ProviderKind::Bitbucket | ProviderKind::AzureDevOps | ProviderKind::Gitea
    );
    assert_eq!(
        cx.debug_bounds("hosted.conversation.threads-stale")
            .is_some(),
        !shared,
        "{kind:?}"
    );
    assert_eq!(
        cx.debug_bounds("hosted.conversation.stale").is_some(),
        shared,
        "{kind:?}"
    );
    // Read again, the line goes.
    fake.host.recover();
    view.update(cx, HostedView::reload);
    settle(cx);
    assert!(
        cx.debug_bounds("hosted.conversation.threads-stale")
            .is_none()
    );
    assert!(cx.debug_bounds("hosted.conversation.stale").is_none());
}
on_each_host!(the_conversation_says_when_its_threads_werent_updated);

/// Where the host lists a pull request's conversation and the comments
/// on its diff's lines at one place, opening it and reading it again
/// each read that place `reads` times: once for the two. Before, once
/// for each.
fn the_threads_come_with_the_conversation_where_they_are_one_read(
    cx: &mut TestAppContext,
    kind: ProviderKind,
    reads: usize,
) {
    let path = threads_path(kind);
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.start_thread("grace", Some(2), None, "Why 2?");
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let opening = fake.host.take();
    let reads_of = |seen: &[super::open_requests::Seen]| {
        asked(seen, api(kind))
            .iter()
            .filter(|asked| {
                asked
                    .strip_prefix("GET ")
                    .map(|url| url.trim_end_matches(" 304"))
                    .is_some_and(|url| url.ends_with(path))
            })
            .count()
    };
    assert_eq!(
        reads_of(&opening),
        reads,
        "{kind:?}: {:?}",
        asked(&opening, api(kind))
    );
    assert_eq!(view.read_with(cx, |view, _| view.line_comments(1).len()), 1);
    assert!(matches!(
        view.read_with(cx, |view, _| view.conversation(1).cloned()),
        Some(crate::hosted::Conversation::Loaded(comments)) if comments.len() == 1
    ));
    // And again on Reload, once.
    fake.change(|world| {
        world.start_thread("grace", Some(3), None, "And 3?");
    });
    view.update(cx, HostedView::reload);
    settle(cx);
    let again = fake.host.take();
    assert_eq!(
        reads_of(&again),
        reads,
        "{kind:?}: {:?}",
        asked(&again, api(kind))
    );
    assert_eq!(view.read_with(cx, |view, _| view.line_comments(1).len()), 2);
    // Files shows them with nothing more read there.
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_eq!(reads_of(&fake.host.take()), 0, "{kind:?}");
}

#[gpui_kit::test]
fn bitbucket_reads_the_threads_with_the_conversation(cx: &mut TestAppContext) {
    the_threads_come_with_the_conversation_where_they_are_one_read(cx, ProviderKind::Bitbucket, 1);
}

#[gpui_kit::test]
fn azure_devops_reads_the_threads_with_the_conversation(cx: &mut TestAppContext) {
    // And once more for what happened to it (votes and the like), which
    // Azure DevOps lists among the threads too, and reads apart.
    the_threads_come_with_the_conversation_where_they_are_one_read(
        cx,
        ProviderKind::AzureDevOps,
        2,
    );
}

/// What the conversation and Files draw of a pull request's threads is
/// worked out once for each read of its line comments or its files,
/// and each change made here: not on every frame. Before, each frame
/// walked every line comment for the conversation's rows, again for
/// each row that draws a thread, and again for the unresolved count.
#[gpui_kit::test]
fn the_threads_are_worked_out_once_for_each_read(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    let mut first = 0;
    fake.change(|world| {
        first = world.start_thread("grace", Some(2), None, "Why 2?");
        let settled = world.start_thread("grace", Some(3), None, "Fine");
        world.resolve(settled, true);
        world.start_thread_in("src/gone.rs", "grace", Some(2), None, "Why this file?");
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let builds =
        |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.thread_index_builds());
    let frames = |cx: &mut VisualTestContext| {
        for _ in 0..5 {
            view.update(cx, |_, cx| cx.notify());
            settle(cx);
        }
    };
    // The conversation lists the three threads, frame after frame.
    assert_eq!(
        view.read_with(cx, |view, _| view.review_threads(1).len()),
        3
    );
    let conversation = builds(cx);
    frames(cx);
    assert_eq!(builds(cx), conversation, "nothing was read");
    // Files: once more as its files come in, which the unresolved
    // threads are in the order of.
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let files = builds(cx);
    assert!(files > conversation);
    assert!(cx.debug_bounds("hosted.threads.unresolved").is_some());
    // The top, the files' head, the file, and under it the thread on
    // a file no longer changed.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll().1), 4);
    frames(cx);
    view.update(cx, |view, cx| view.show_unresolved(true, cx));
    frames(cx);
    assert_eq!(builds(cx), files, "nothing was read");
    // A file marked viewed keeps its open thread, with nothing worked
    // out again.
    view.update(cx, |view, cx| {
        let Some(Files::Loaded(files)) = view.files(1) else {
            panic!("the files are in");
        };
        let file = files[0].clone();
        view.mark_viewed(1, &file, true, 1_800_000_000, cx);
    });
    frames(cx);
    assert!(card_shows(&view, cx, 0));
    assert_eq!(builds(cx), files, "nothing was read");
    // A thread resolved here is a change to them: once more.
    let thread = fake.world().thread_name(first);
    view.update(cx, |view, cx| view.toggle_thread_resolved(&thread, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.unresolved_threads(1).len()),
        1
    );
    let resolved = builds(cx);
    assert_eq!(resolved, files + 1);
    frames(cx);
    assert_eq!(builds(cx), resolved);
    // And a new read: once more.
    fake.change(|world| {
        world.start_thread("grace", Some(3), None, "And 3?");
    });
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.review_threads(1).len()),
        4
    );
    let read = builds(cx);
    assert!(read > resolved);
    frames(cx);
    assert_eq!(builds(cx), read);
}
