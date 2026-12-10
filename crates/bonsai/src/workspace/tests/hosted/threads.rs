//! Comments on the lines of a pull request's diff, run against a fake of
//! every host, each with its own kind of thread: GitHub's review threads
//! (resolved over GraphQL), GitLab's discussions with positions,
//! Bitbucket's inline comments and their replies, Gitea's reviews with
//! comments, Azure DevOps's threads with a status. A comment on a line, a
//! reply, resolving and reopening must do the same thing on each, where
//! the host can, and show the same after everything is read again.

use bonsai_providers::{MergeBlocker, ProviderKind};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::flows::SEND;
use super::hosts::{
    ADDED_ROW, FILE, Fake, LAST_ROW, PATCH, REMOVED_ROW, World, on_each_host, open_pulls,
};
use super::open_requests::settle;
use super::parity::{assert_no_error, conversation, seen, shown_as};
use crate::hosted::{DetailSection, Files, HostedView};

/// A thread as it shows: what it goes by, the line it is on in the new
/// file or (a removed line) the old one, whether it is resolved, and who
/// said what, oldest first.
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    thread: String,
    line: Option<u32>,
    old_line: Option<u32>,
    /// The first line of a comment on several lines, in the new file or
    /// (a removed line) the old one.
    start: Option<u32>,
    old_start: Option<u32>,
    resolved: bool,
    said: Vec<(String, String)>,
}

/// The threads on pull request 1's diff as they show, in the order they
/// do.
fn threads(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Vec<Shown> {
    view.read_with(cx, |view, _| {
        let mut shown: Vec<Shown> = Vec::new();
        for comment in view.line_comments(1) {
            assert_eq!(comment.path, FILE);
            let said = (
                comment.comment.author.name().to_owned(),
                comment.comment.body.clone(),
            );
            match shown.iter_mut().find(|t| t.thread == comment.thread) {
                Some(thread) => {
                    // A thread is on one line, and resolved as one.
                    assert_eq!(
                        (thread.line, thread.old_line, thread.resolved),
                        (comment.line, comment.old_line, comment.resolved),
                        "{comment:?}"
                    );
                    assert_eq!(
                        (thread.start, thread.old_start),
                        (comment.start_line, comment.old_start_line),
                        "{comment:?}"
                    );
                    thread.said.push(said);
                }
                None => shown.push(Shown {
                    thread: comment.thread.clone(),
                    line: comment.line,
                    old_line: comment.old_line,
                    start: comment.start_line,
                    old_start: comment.old_start_line,
                    resolved: comment.resolved,
                    said: vec![said],
                }),
            }
        }
        shown
    })
}

/// The threads `world` holds, as they should show.
fn held(world: &World) -> Vec<Shown> {
    world
        .threads
        .iter()
        .map(|thread| Shown {
            thread: world.thread_name(thread.id),
            line: thread.new_line,
            // A line of the new file shows as that, whatever the old
            // file's line beside it is.
            old_line: thread.old_line.filter(|_| thread.new_line.is_none()),
            start: thread.new_start,
            old_start: thread.old_start,
            resolved: thread.resolved,
            said: thread
                .said()
                .into_iter()
                .map(|(who, body)| {
                    let who = if who == "ada" { "Ada" } else { "Grace" };
                    (shown_as(world.kind, who), body.to_owned())
                })
                .collect(),
        })
        .collect()
}

/// Opens pull request 1's Files on a fake of `kind`.
pub(super) fn open_files<'a>(
    cx: &'a mut TestAppContext,
    kind: ProviderKind,
    fake: &Fake,
) -> (
    gpui_kit::Entity<HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (_workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_no_error(&view, cx);
    view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => {
            let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
            assert_eq!(paths, [FILE], "{kind:?}");
            // With its lines, on every host: also where the host lists
            // the files without them (Azure DevOps, whose lines are made
            // from the file before and after).
            assert_eq!(files[0].patch.as_deref(), Some(PATCH), "{kind:?}");
            assert_eq!((files[0].additions, files[0].deletions), (1, 1), "{kind:?}");
        }
        other => panic!("{kind:?}: the files aren't in: {other:?}"),
    });
    (view, cx, dir)
}

/// Opens the comment box under row `row` of [`FILE`]'s diff, as picking
/// the line does, and types `words` into it.
pub(super) fn write_on_row(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
    kind: ProviderKind,
    row: usize,
    words: &str,
) {
    write_on_rows(view, cx, kind, row, row, words);
}

/// Opens the comment box under rows `first` to `last` of [`FILE`]'s
/// diff, as dragging over the lines does, and types `words` into it.
pub(super) fn write_on_rows(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
    kind: ProviderKind,
    first: usize,
    last: usize,
    words: &str,
) {
    view.update(cx, |view, cx| view.select_lines(FILE, first, last, cx));
    assert!(
        view.read_with(cx, |view, _| view.has_line_box()),
        "{kind:?}: a box opens under the line"
    );
    write(view, cx, words);
}

/// Sends what is written in the box under a line, with the send key.
pub(super) fn send_line_comment(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(SEND);
}

/// Types `words` into the box that is open under a line or a thread.
pub(super) fn write(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext, words: &str) {
    let composer = view.read_with(cx, |view, _| view.line_composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_input(words);
    settle(cx);
}

/// How many of `sent` changed something on the host.
pub(super) fn writes(sent: &[String]) -> usize {
    sent.iter().filter(|s| s.starts_with("POST ")).count()
}

/// A pull request's files are read off the main thread, where what the
/// host answers is made into what shows: on Azure DevOps each file's
/// hunks are a diff of its two blobs, up to a megabyte a side. Before,
/// the read was polled on the main thread, and the window stood still
/// for as long as the diffs took.
fn reads_the_files_off_the_main_thread(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let executor = cx.executor();
    fake.host
        .tell_main_thread(move || executor.is_main_thread());
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    fake.host.take();
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_no_error(&view, cx);
    assert!(matches!(
        view.read_with(cx, |view, _| view.files(1).cloned()),
        Some(Files::Loaded(_))
    ));
    // What lists the files on each host, and on Azure DevOps the blobs
    // their lines are made from.
    let lists = match kind {
        ProviderKind::GitHub | ProviderKind::Gitea => "/pulls/1/files",
        ProviderKind::GitLab => "/merge_requests/1/diffs",
        ProviderKind::Bitbucket => "/pullrequests/1/diff",
        ProviderKind::AzureDevOps => "/changes?",
    };
    let asked = fake.host.take();
    let files: Vec<_> = asked
        .iter()
        .filter(|seen| seen.url().contains(lists) || seen.url().contains("/blobs/"))
        .collect();
    assert!(!files.is_empty(), "{kind:?}: {asked:?}");
    for seen in files {
        assert!(!seen.on_main(), "{kind:?}: {seen:?}");
    }
}
on_each_host!(reads_the_files_off_the_main_thread);

fn reads_the_threads_on_a_diff(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let mut ids = (0, 0);
    fake.change(|world| {
        let asked = world.start_thread("grace", Some(2), None, "Why 2?");
        world.reply(asked, "grace", "Spell it out");
        let kept = world.start_thread("grace", None, Some(2), "Keep this line");
        world.resolve(kept, true);
        ids = (asked, kept);
    });
    let (asked, kept) = ids;
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    // Two threads: Grace's two comments on the added line as one, and
    // her resolved one on the removed line.
    let shown = threads(&view, cx);
    assert_eq!(shown, held(&fake.world()), "{kind:?}");
    assert_eq!(shown.len(), 2);
    assert_eq!((shown[0].line, shown[0].old_line), (Some(2), None));
    assert_eq!((shown[1].line, shown[1].old_line), (None, Some(2)));
    assert_eq!(
        (shown[0].resolved, shown[1].resolved),
        (false, true),
        "{kind:?}"
    );
    assert_eq!(shown[0].said.len(), 2, "{kind:?}");
    // They are the diff's, not the conversation's, also where the host
    // lists both together.
    assert_eq!(
        conversation(&view, cx),
        [(shown_as(kind, "Grace"), "Ready for a look".to_owned())]
    );
    // Grace replies again, settles the first and reopens the other, on
    // the website: read again, each thread shows as it is now.
    fake.change(|world| {
        world.reply(asked, "grace", "Never mind");
        world.resolve(asked, true);
        world.resolve(kept, false);
    });
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    let shown = threads(&view, cx);
    assert_eq!(shown, held(&fake.world()), "{kind:?}");
    assert_eq!(shown[0].said.len(), 3);
    assert_eq!((shown[0].resolved, shown[1].resolved), (true, false));
    assert_eq!(conversation(&view, cx).len(), 1);
}
on_each_host!(reads_the_threads_on_a_diff);

fn comments_on_a_line_of_a_diff(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    assert_eq!(threads(&view, cx), []);
    // On the added line.
    write_on_row(&view, cx, kind, ADDED_ROW, "Why 2?");
    fake.host.take();
    send_line_comment(cx);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert_eq!(writes(&sent), 1, "{sent:?}");
    let world = fake.world();
    assert_eq!(world.threads.len(), 1, "{sent:?}");
    assert_eq!(world.threads[0].path, FILE);
    assert_eq!(world.threads[0].new_line, Some(2), "{sent:?}");
    assert_eq!(world.threads[0].said(), [("ada", "Why 2?")]);
    assert!(!world.threads[0].resolved);
    // It shows on its line at once, as Ada's, and the box is gone.
    assert_eq!(threads(&view, cx), held(&world), "{sent:?}");
    assert!(!view.read_with(cx, |view, _| view.has_line_box()));
    // On the removed line: the old file's.
    write_on_row(&view, cx, kind, REMOVED_ROW, "Keep this line");
    fake.host.take();
    send_line_comment(cx);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert_eq!(writes(&sent), 1, "{sent:?}");
    let world = fake.world();
    assert_eq!(world.threads.len(), 2, "{sent:?}");
    assert_eq!(
        (world.threads[1].new_line, world.threads[1].old_line),
        (None, Some(2)),
        "{sent:?}"
    );
    let shown = threads(&view, cx);
    assert_eq!(shown, held(&world), "{sent:?}");
    assert_eq!((shown[1].line, shown[1].old_line), (None, Some(2)));
    // Neither went to the conversation.
    assert_eq!(world.comments.len(), 1, "{sent:?}");
    assert_eq!(conversation(&view, cx).len(), 1);
    // Read again, each is there once, in the thread it was in.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(threads(&view, cx), held(&world));
    assert_eq!(conversation(&view, cx).len(), 1);
}
on_each_host!(comments_on_a_line_of_a_diff);

/// Lines 2 and 3 of the new file picked together go as one comment on
/// both, where the host has such a thing: everywhere but Gitea, which
/// takes the last line alone.
fn comments_on_several_lines_of_a_diff(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let ranges = view.read_with(cx, |view, _| view.can_comment_on_line_ranges());
    assert_eq!(ranges, kind != ProviderKind::Gitea, "{kind:?}");
    write_on_rows(&view, cx, kind, ADDED_ROW, LAST_ROW, "Both of these");
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_rows(1, FILE)),
        Some(if ranges {
            (ADDED_ROW, LAST_ROW)
        } else {
            (LAST_ROW, LAST_ROW)
        }),
        "{kind:?}"
    );
    fake.host.take();
    send_line_comment(cx);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    // One comment, not one a line.
    assert_eq!(writes(&sent), 1, "{sent:?}");
    let world = fake.world();
    assert_eq!(world.threads.len(), 1, "{sent:?}");
    assert_eq!(world.threads[0].said(), [("ada", "Both of these")]);
    assert_eq!(
        (world.threads[0].new_start, world.threads[0].new_line),
        (ranges.then_some(2), Some(3)),
        "{sent:?}"
    );
    assert_eq!(world.threads[0].old_start, None, "{sent:?}");
    // It shows on its lines at once, and after everything is read again.
    let shown = threads(&view, cx);
    assert_eq!(shown, held(&world), "{sent:?}");
    assert_eq!(
        (shown[0].start, shown[0].line),
        (ranges.then_some(2), Some(3)),
        "{kind:?}"
    );
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(threads(&view, cx), held(&world), "{kind:?}");
    assert_eq!(conversation(&view, cx).len(), 1);
}
on_each_host!(comments_on_several_lines_of_a_diff);

/// A comment made on several lines on the website shows as one on all
/// of them, on each host that has such a thing.
fn reads_a_comment_on_several_lines(cx: &mut TestAppContext, kind: ProviderKind) {
    if kind == ProviderKind::Gitea {
        // Gitea's comments are each on one line.
        return;
    }
    let fake = Fake::new(kind);
    let mut first = 0;
    fake.change(|world| {
        first = world.start_thread_on_lines("grace", 2, 3, "Both of these");
        world.reply(first, "grace", "Together");
        world.start_thread("grace", Some(2), None, "Just this");
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let shown = threads(&view, cx);
    assert_eq!(shown, held(&fake.world()), "{kind:?}");
    // The reply is on the same lines as what it answers; the comment on
    // one line has no first line apart from it.
    assert_eq!((shown[0].start, shown[0].line), (Some(2), Some(3)));
    assert_eq!(shown[0].said.len(), 2);
    assert_eq!((shown[1].start, shown[1].line), (None, Some(2)));
}
on_each_host!(reads_a_comment_on_several_lines);

fn replies_in_a_thread(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let mut first = 0;
    fake.change(|world| {
        first = world.start_thread("grace", Some(2), None, "Why 2?");
        world.reply(first, "grace", "Spell it out");
        world.start_thread("grace", Some(3), None, "And this?");
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let name = fake.world().thread_name(first);
    if !view.read_with(cx, |view, _| view.can_reply_to_threads()) {
        // Gitea's API takes no reply to a line comment: none is offered,
        // rather than a Reply that fails each time it is sent.
        assert_eq!(kind, ProviderKind::Gitea);
        return;
    }
    view.update(cx, |view, cx| view.set_reply_thread(Some(name), cx));
    write(&view, cx, "Because it is");
    fake.host.take();
    cx.simulate_keystrokes(SEND);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert_eq!(writes(&sent), 1, "{sent:?}");
    // The host has it in Grace's thread, after her two, and nothing
    // else changed.
    let world = fake.world();
    assert_eq!(world.threads.len(), 2, "{sent:?}");
    assert_eq!(
        world.threads[0].said(),
        [
            ("grace", "Why 2?"),
            ("grace", "Spell it out"),
            ("ada", "Because it is")
        ],
        "{sent:?}"
    );
    assert_eq!(world.threads[1].said().len(), 1);
    assert_eq!(world.comments.len(), 1, "{sent:?}");
    // It shows there at once, and the box is gone.
    assert_eq!(threads(&view, cx), held(&world), "{sent:?}");
    assert!(!view.read_with(cx, |view, _| view.has_line_box()));
    // And after everything is read again.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(threads(&view, cx), held(&world));
    // Grace answers on the website; Ada replies to that: still the one
    // thread, in order.
    fake.change(|world| {
        world.reply(first, "grace", "Fair");
    });
    view.update(cx, HostedView::reload);
    settle(cx);
    let name = fake.world().thread_name(first);
    view.update(cx, |view, cx| view.set_reply_thread(Some(name), cx));
    write(&view, cx, "Thanks");
    fake.host.take();
    cx.simulate_keystrokes(SEND);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let world = fake.world();
    assert_eq!(world.threads[0].said().len(), 5, "{sent:?}");
    assert_eq!(world.threads[0].said()[4], ("ada", "Thanks"));
    assert_eq!(threads(&view, cx), held(&world), "{sent:?}");
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(threads(&view, cx), held(&world));
}
on_each_host!(replies_in_a_thread);

fn resolves_and_reopens_a_thread(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let mut first = 0;
    fake.change(|world| {
        first = world.start_thread("grace", Some(2), None, "Why 2?");
        world.reply(first, "grace", "Spell it out");
        world.start_thread("grace", Some(3), None, "And this?");
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let name = fake.world().thread_name(first);
    if !view.read_with(cx, |view, _| view.can_resolve_threads()) {
        // Gitea's API resolves nothing: no Resolve is offered. One
        // resolved on the website still shows as resolved.
        assert_eq!(kind, ProviderKind::Gitea);
        fake.host.take();
        view.update(cx, |view, cx| view.toggle_thread_resolved(&name, cx));
        let sent = seen(cx, kind, &fake.host);
        assert_eq!(writes(&sent), 0, "{sent:?}");
        fake.change(|world| world.resolve(first, true));
        view.update(cx, HostedView::reload);
        settle(cx);
        let shown = threads(&view, cx);
        assert_eq!(shown, held(&fake.world()));
        assert_eq!((shown[0].resolved, shown[1].resolved), (true, false));
        return;
    }
    for resolved in [true, false, true] {
        fake.host.take();
        view.update(cx, |view, cx| view.toggle_thread_resolved(&name, cx));
        let sent = seen(cx, kind, &fake.host);
        assert_no_error(&view, cx);
        // The host has the whole thread so, and the other one as it was.
        let world = fake.world();
        assert_eq!(
            (world.threads[0].resolved, world.threads[1].resolved),
            (resolved, false),
            "{sent:?}"
        );
        assert_eq!(world.threads[0].said().len(), 2, "{sent:?}");
        // It shows so at once, and after everything is read again.
        let shown = threads(&view, cx);
        assert_eq!(shown, held(&world), "{sent:?}");
        assert_eq!(shown[0].resolved, resolved);
        view.update(cx, HostedView::reload);
        settle(cx);
        assert_no_error(&view, cx);
        assert_eq!(threads(&view, cx), held(&world), "{sent:?}");
    }
    // A reply in the resolved thread, once it is shown in full, stays in
    // it.
    view.update(cx, |view, cx| {
        view.toggle_thread_expanded(&name, cx);
        view.set_reply_thread(Some(name), cx);
    });
    write(&view, cx, "Done");
    cx.simulate_keystrokes(SEND);
    settle(cx);
    assert_no_error(&view, cx);
    let world = fake.world();
    assert_eq!(world.threads[0].said().len(), 3);
    assert_eq!(threads(&view, cx), held(&world));
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(threads(&view, cx), held(&world));
}
on_each_host!(resolves_and_reopens_a_thread);

fn a_failed_read_again_keeps_the_threads(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| {
        let asked = world.start_thread("grace", Some(2), None, "Why 2?");
        world.reply(asked, "grace", "Spell it out");
        world.resolve(asked, true);
    });
    let (view, cx, _dir) = open_files(cx, kind, &fake);
    let before = threads(&view, cx);
    assert_eq!(before, held(&fake.world()));
    // The host is down for the threads as everything is read again.
    let path = match kind {
        ProviderKind::GitHub => "/pulls/1/comments",
        ProviderKind::GitLab => "/merge_requests/1/discussions",
        ProviderKind::Bitbucket => "/pullrequests/1/comments",
        ProviderKind::Gitea => "/pulls/1/reviews",
        ProviderKind::AzureDevOps => "/pullRequests/1/threads",
    };
    fake.host.fail(path, 4, 502, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    // The thread stays on its line, resolved as it was, under a line
    // that says it wasn't read again.
    assert_eq!(threads(&view, cx), before, "{kind:?}");
    let stale = view.read_with(cx, |view, _| view.line_comments_stale(1).map(str::to_owned));
    assert!(
        stale.as_deref().is_some_and(|why| why.contains("502")),
        "{kind:?}: {stale:?}"
    );
    // Back up, it is read again by itself, and the line goes.
    fake.host.recover();
    fake.change(|world| {
        let asked = world.threads[0].id;
        world.reply(asked, "grace", "Never mind");
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    settle(cx);
    assert_eq!(threads(&view, cx), held(&fake.world()), "{kind:?}");
    assert_eq!(
        view.read_with(cx, |view, _| view.line_comments_stale(1).map(str::to_owned)),
        None
    );
}
on_each_host!(a_failed_read_again_keeps_the_threads);

/// GitHub answers with a hundred review threads at once. One left
/// unresolved after a hundred resolved ones holds the merge back all the
/// same, and is counted.
#[gpui_kit::test]
fn an_unresolved_thread_past_the_first_hundred_blocks_the_merge_on_github(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    let mut last = 0;
    fake.change(|world| {
        world.requires_resolved_threads = true;
        for n in 0..101 {
            last = world.start_thread("grace", Some(2), None, &format!("Thread {n}"));
            world.resolve(last, n < 100);
        }
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let blockers = |cx: &mut VisualTestContext| {
        // The merge is asked about a moment after the list.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        settle(cx);
        view.read_with(cx, |view, _| {
            view.merge_readiness(1)
                .map(|readiness| readiness.blockers.clone())
        })
    };
    assert_eq!(
        blockers(cx),
        Some(vec![MergeBlocker::UnresolvedConversations(Some(1))])
    );
    // Two more past the first hundred: each is counted.
    fake.change(|world| {
        for _ in 0..2 {
            world.start_thread("grace", Some(3), None, "And this?");
        }
    });
    view.update(cx, HostedView::reload);
    assert_eq!(
        blockers(cx),
        Some(vec![MergeBlocker::UnresolvedConversations(Some(3))])
    );
    // All resolved on the website: nothing holds it back.
    fake.change(|world| {
        let ids: Vec<u64> = world.threads.iter().map(|thread| thread.id).collect();
        for id in ids {
            world.resolve(id, true);
        }
    });
    view.update(cx, HostedView::reload);
    assert_eq!(blockers(cx), Some(Vec::new()));
}
