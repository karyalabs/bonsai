//! The detail pane and the list draw only the rows on screen: what rows
//! they have, and that they stay in step with what's shown.

use std::fmt::Write as _;

use gpui_kit::{TestAppContext, VisualTestContext};

use super::{
    open_requests::{Host, open_list, settle},
    pull,
};
use crate::hosted::{DetailSection, Files, HostedView};

/// A file's diff of `lines` lines in one hunk, as JSON text.
fn patch(lines: usize) -> String {
    let mut patch = format!("@@ -1,{lines} +1,{lines} @@");
    for n in 1..lines {
        let _ = write!(patch, "\\n+line {n}");
    }
    patch
}

fn host() -> std::sync::Arc<Host> {
    Host::new(vec![
        (
            "/repos/ada/engine/pulls?",
            format!(
                "[{},{}]",
                pull(2, "other", "ada/engine", false),
                pull(1, "feature", "ada/engine", false)
            ),
        ),
        ("/pulls/1", pull(1, "feature", "ada/engine", false)),
        ("/pulls/2", pull(2, "other", "ada/engine", false)),
        (
            "/issues/2/comments",
            r#"[{"id":1,"user":{"login":"grace"},"body":"First.","created_at":"2026-11-11T09:00:00Z"},
                {"id":2,"user":{"login":"linus"},"body":"Third.","created_at":"2026-11-11T11:00:00Z"}]"#
                .to_owned(),
        ),
        (
            "/issues/2/events",
            r#"[{"event":"labeled","actor":{"login":"ada"},"created_at":"2026-11-11T10:00:00Z","label":{"name":"ui"}}]"#
                .to_owned(),
        ),
        (
            "/pulls/2/comments",
            r#"[{"id":5,"path":"src/long.rs","line":90,"side":"RIGHT","user":{"login":"grace"},"body":"Why?","created_at":"2026-11-12T09:00:00Z"}]"#
                .to_owned(),
        ),
        (
            "/pulls/2/files",
            format!(
                r#"[{{"filename":"src/long.rs","status":"modified","additions":99,"deletions":0,"patch":"{}"}},
                    {{"filename":"art.png","status":"added","additions":0,"deletions":0}},
                    {{"filename":"src/short.rs","status":"modified","additions":1,"deletions":1,"patch":"@@ -1 +1 @@\n-a\n+b"}}]"#,
                patch(100)
            ),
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
    ])
}

#[gpui_kit::test]
fn the_detail_pane_has_a_row_for_each_entry_and_each_part_of_a_file(cx: &mut TestAppContext) {
    let host = host();
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(2)
    );
    // The top, two comments with an event between them, the thread on
    // its diff where it started, the reply box.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 6));
    // Two pull requests, and nothing more to load.
    assert_eq!(view.read_with(cx, |view, _| view.list_scroll()), (0, 2));

    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let files = view.read_with(cx, |view, _| match view.files(2) {
        Some(Files::Loaded(files)) => files.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!(files.len(), 3);
    // The top and the review bar; three rows for the 100 lines of the
    // first file, 40 lines a row; one for the file with no diff and one
    // for the short one.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 7));

    // A viewed file folds to its header: one row.
    view.update(cx, |view, cx| view.set_viewed(2, &files[0], true, cx));
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.is_viewed(2, &files[0])));
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 5));
    view.update(cx, |view, cx| view.set_viewed(2, &files[0], false, cx));
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 7));

    // Another pull request starts from its own rows: no comments, so
    // the top, that there are none, and the reply box.
    view.update(cx, |view, cx| {
        view.show_section(DetailSection::Conversation, cx);
        view.select(1, cx);
    });
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 3));
}

/// Settles, and draws the window, which lays out the rows on screen.
fn draw(cx: &mut VisualTestContext) {
    settle(cx);
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

/// Comments `ids`, an hour apart in that order, as JSON. The one with
/// id `long` says much more.
fn comments(ids: &[u32], long: Option<u32>) -> String {
    let all: Vec<String> = ids
        .iter()
        .enumerate()
        .map(|(at, id)| {
            let body = if long == Some(*id) {
                "Much more to say. ".repeat(40)
            } else {
                format!("Comment {id}.")
            };
            format!(
                r#"{{"id":{id},"user":{{"login":"grace"}},"body":"{body}","created_at":"2026-11-{:02}T{:02}:00:00Z"}}"#,
                11 + at / 24,
                at % 24
            )
        })
        .collect();
    format!("[{}]", all.join(","))
}

/// A host whose pull request 2 has comments 1 to 40, no events and no
/// threads on its diff.
fn talkative() -> std::sync::Arc<Host> {
    let host = host();
    host.set("/issues/2/events", "[]".to_owned());
    host.set("/pulls/2/comments", "[]".to_owned());
    host.set(
        "/issues/2/comments",
        comments(&(1..=40).collect::<Vec<_>>(), None),
    );
    host
}

#[gpui_kit::test]
fn typing_reaches_a_comment_box_scrolled_out_of_view(cx: &mut TestAppContext) {
    let host = talkative();
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    draw(cx);
    // The top, 40 comments and the reply box, which is far below.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 42));
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    draw(cx);
    let focus = composer.read_with(cx, gpui_kit::Focusable::focus_handle);
    assert!(view.read_with(cx, |view, _| view.detail_row_holds(41, &focus)));
    // Taking the keyboard scrolled to the box: back to the top.
    view.update(cx, |view, _| view.scroll_detail_to(0, 0.));
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll().0), 0);
    cx.simulate_input("typed unseen");
    draw(cx);
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        "typed unseen"
    );

    // So does a comment's editor, once the pane is scrolled away from it.
    view.update_in(cx, |view, window, cx| view.edit_comment("38", window, cx));
    draw(cx);
    let editor = view.read_with(cx, |view, _| view.comment_edit().unwrap().1.clone());
    let focus = editor.read_with(cx, gpui_kit::Focusable::focus_handle);
    // Comment 38 is row 38: the top is row 0.
    assert!(view.read_with(cx, |view, _| view.detail_row_holds(38, &focus)));
    view.update(cx, |view, _| view.scroll_detail_to(0, 0.));
    draw(cx);
    // The caret is at the start.
    cx.simulate_input(" More.");
    draw(cx);
    assert_eq!(
        editor.read_with(cx, |input, _| input.value().to_string()),
        " More.Comment 38."
    );
    // Closed, its row no longer holds it.
    view.update(cx, HostedView::cancel_comment_edit);
    draw(cx);
    assert!(!view.read_with(cx, |view, _| view.detail_row_holds(38, &focus)));
}

#[gpui_kit::test]
fn the_conversation_stays_put_as_it_is_read_again(cx: &mut TestAppContext) {
    let host = talkative();
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    draw(cx);
    // Comment 20, a little way in.
    view.update(cx, |view, _| view.scroll_detail_to(20, 5.));
    draw(cx);
    let at = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| (view.detail_scroll(), view.detail_offset()))
    };
    assert_eq!(at(cx), ((20, 42), 5.));

    // Read again with nothing changed: 304s, and the pane where it was.
    view.update(cx, HostedView::reload);
    draw(cx);
    assert_eq!(at(cx), ((20, 42), 5.));

    // Comment 3 was deleted above, 30 below says much more, and 41 and
    // 42 are new: the pane is still on comment 20, now a row higher.
    let mut ids: Vec<u32> = (1..=42).collect();
    ids.retain(|id| *id != 3);
    host.set("/issues/2/comments", comments(&ids, Some(30)));
    view.update(cx, HostedView::reload);
    draw(cx);
    assert_eq!(at(cx), ((19, 43), 5.));

    // An event comes between the first comments: a row lower.
    host.set(
        "/issues/2/events",
        r#"[{"event":"labeled","actor":{"login":"ada"},"created_at":"2026-11-11T00:30:00Z","label":{"name":"ui"}}]"#
            .to_owned(),
    );
    host.set("/pulls/2", pull(2, "other", "ada/engine", true));
    host.set(
        "/repos/ada/engine/pulls?",
        format!(
            "[{},{}]",
            pull(2, "other", "ada/engine", true),
            pull(1, "feature", "ada/engine", false)
        ),
    );
    view.update(cx, HostedView::reload);
    draw(cx);
    assert_eq!(at(cx), ((20, 44), 5.));

    // Deleting a comment here, above the pane, moves it a row up too.
    view.update(cx, |view, cx| {
        view.confirm_delete_comment(Some("2"), cx);
        view.delete_comment(cx);
    });
    draw(cx);
    assert_eq!(at(cx), ((19, 43), 5.));

    // Another pull request starts at the top, and so does this one when
    // it's come back to.
    view.update(cx, |view, cx| view.select(1, cx));
    draw(cx);
    assert_eq!(at(cx), ((0, 3), 0.));
    view.update(cx, |view, cx| view.select(2, cx));
    draw(cx);
    assert_eq!(at(cx), ((0, 43), 0.));
}

#[gpui_kit::test]
fn the_list_stays_put_as_it_is_read_again_and_shows_what_is_selected(cx: &mut TestAppContext) {
    let pulls = |numbers: std::ops::RangeInclusive<u64>| {
        let all: Vec<String> = numbers
            .rev()
            .map(|n| pull(n, &format!("branch-{n}"), "ada/engine", false))
            .collect();
        format!("[{}]", all.join(","))
    };
    let host = host();
    host.set("/repos/ada/engine/pulls?", pulls(1..=60));
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    draw(cx);
    let at = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| (view.list_scroll(), view.list_offset()))
    };
    assert_eq!(at(cx), ((0, 60), 0.));
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(60)
    );

    // Scrolled to #48, then read again with two new pull requests
    // first: the list is still on #48, two rows lower.
    view.update(cx, |view, _| view.scroll_list_to(12, 3.));
    draw(cx);
    assert_eq!(at(cx), ((12, 60), 3.));
    view.update(cx, HostedView::reload);
    draw(cx);
    assert_eq!(at(cx), ((12, 60), 3.));
    host.set("/repos/ada/engine/pulls?", pulls(1..=62));
    view.update(cx, HostedView::reload);
    draw(cx);
    assert_eq!(at(cx), ((14, 62), 3.));

    // At its very top, the list shows what comes first.
    view.update(cx, |view, _| view.scroll_list_to(0, 0.));
    draw(cx);
    host.set("/repos/ada/engine/pulls?", pulls(1..=63));
    view.update(cx, HostedView::reload);
    draw(cx);
    assert_eq!(at(cx), ((0, 63), 0.));

    // Selecting one far below, as a `#1` in a comment does, scrolls
    // its row into view; one above, to the pane's top.
    view.update(cx, |view, cx| view.select(1, cx));
    draw(cx);
    let ((top, _), _) = at(cx);
    assert!(top > 20 && top <= 62, "scrolled to row {top}");
    assert!(view.read_with(cx, |view, _| view.list_shows(62)));
    view.update(cx, |view, cx| view.select(60, cx));
    draw(cx);
    assert_eq!(at(cx), ((3, 63), 0.));
    // Selecting what already shows moves nothing.
    view.update(cx, |view, cx| view.select(58, cx));
    draw(cx);
    assert_eq!(at(cx), ((3, 63), 0.));
}

#[gpui_kit::test]
fn a_comment_box_is_held_by_the_part_of_the_file_it_is_under(cx: &mut TestAppContext) {
    let host = host();
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    draw(cx);
    // The top, the review bar, then the long file's three parts.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 7));
    let composer = view.read_with(cx, |view, _| view.line_composer().cloned().unwrap());
    let focus = composer.read_with(cx, gpui_kit::Focusable::focus_handle);
    let held = |cx: &mut VisualTestContext| -> Vec<usize> {
        view.read_with(cx, |view, _| {
            (0..7)
                .filter(|row| view.detail_row_holds(*row, &focus))
                .collect()
        })
    };
    assert_eq!(held(cx), Vec::<usize>::new());

    // Lines picked across two parts: rows 38 to 45 of the diff. The box
    // is under the last, in the second part.
    view.update(cx, |view, cx| view.select_lines("src/long.rs", 38, 45, cx));
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_rows(2, "src/long.rs")),
        Some((38, 45))
    );
    assert_eq!(held(cx), [3]);

    // A reply to the thread on line 90: in the third part.
    let thread = view.read_with(cx, |view, _| view.line_comments(2)[0].thread.clone());
    view.update(cx, |view, cx| view.set_reply_thread(Some(thread), cx));
    draw(cx);
    assert_eq!(held(cx), [4]);
    // Typed with the pane at its top, it reaches the box.
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    view.update(cx, |view, _| view.scroll_detail_to(0, 0.));
    draw(cx);
    cx.simulate_input("Because");
    draw(cx);
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        "Because"
    );

    // Closed, no row holds it.
    view.update(cx, |view, cx| view.set_reply_thread(None, cx));
    draw(cx);
    assert_eq!(held(cx), Vec::<usize>::new());
}

#[gpui_kit::test]
fn the_row_a_key_selects_scrolls_into_view(cx: &mut TestAppContext) {
    use crate::list_keys::ListMove;
    let all: Vec<String> = (1..=60)
        .rev()
        .map(|n| pull(n, &format!("branch-{n}"), "ada/engine", false))
        .collect();
    let host = host();
    host.set("/repos/ada/engine/pulls?", format!("[{}]", all.join(",")));
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    draw(cx);
    // Row `row` is #(60 - row). Down through the list: each row selected
    // shows, so the list scrolls once the selection passes its bottom.
    for row in 1..=40_usize {
        view.update(cx, |view, cx| {
            view.move_selection(ListMove::Down, false, cx);
        });
        draw(cx);
        assert_eq!(
            view.read_with(cx, |view, _| view.selected_number()),
            Some(60 - row as u64)
        );
        assert!(
            view.read_with(cx, |view, _| view.list_shows(row)),
            "row {row} is out of view"
        );
    }
    assert!(view.read_with(cx, |view, _| view.list_scroll().0) > 0);
    // And back up, and to both ends.
    for row in (30..40).rev() {
        view.update(cx, |view, cx| {
            view.move_selection(ListMove::Up, false, cx);
        });
        draw(cx);
        assert!(
            view.read_with(cx, |view, _| view.list_shows(row)),
            "row {row} is out of view"
        );
    }
    view.update(cx, |view, cx| {
        view.move_selection(ListMove::Last, false, cx);
    });
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(1)
    );
    assert!(view.read_with(cx, |view, _| view.list_shows(59)));
    view.update(cx, |view, cx| {
        view.move_selection(ListMove::First, false, cx);
    });
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(60)
    );
    assert_eq!(view.read_with(cx, |view, _| view.list_scroll().0), 0);
}

/// A file of 1,000 lines of diff shows them all, each one a line a
/// comment can go on. Before, the first 400 showed, and a line pointed
/// to the browser for the rest.
#[gpui_kit::test]
fn a_long_file_shows_every_line_and_takes_a_comment_on_any(cx: &mut TestAppContext) {
    let host = host();
    host.set(
        "/pulls/2/files",
        format!(
            r#"[{{"filename":"src/long.rs","status":"modified","additions":999,"deletions":0,"patch":"{}"}}]"#,
            patch(1000)
        ),
    );
    host.set(
        "/pulls/2/comments",
        r#"[{"id":5,"path":"src/long.rs","line":900,"side":"RIGHT","user":{"login":"grace"},"body":"Why?","created_at":"2026-11-12T09:00:00Z"}]"#
            .to_owned(),
    );
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    draw(cx);
    // The top and the review bar, and 25 rows of 40 lines.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 27));
    // Line 900 is row 900 of the diff: its header is row 0.
    view.update(cx, |view, cx| {
        view.select_lines("src/long.rs", 900, 900, cx);
    });
    draw(cx);
    let target = view.read_with(cx, |view, _| view.line_target().cloned());
    assert_eq!(target.and_then(|target| target.new_line), Some(900));
    // The comment box is in the row that holds line 900, with the
    // comment on that line: rows 0 and 1 are the top and the bar.
    let composer = view.read_with(cx, |view, _| view.line_composer().cloned().unwrap());
    let focus = composer.read_with(cx, gpui_kit::Focusable::focus_handle);
    assert!(view.read_with(cx, |view, _| view.detail_row_holds(2 + 900 / 40, &focus)));
}
