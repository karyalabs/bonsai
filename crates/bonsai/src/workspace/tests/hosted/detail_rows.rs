//! The detail pane and the list draw only the rows on screen: what rows
//! they have, and that they stay in step with what's shown.

use std::fmt::Write as _;

use gpui_kit::TestAppContext;

use super::{
    open_requests::{Host, open_list, settle},
    pull,
};
use crate::hosted::{DetailSection, Files};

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
    // The top, two comments with an event between them, the reply box.
    assert_eq!(view.read_with(cx, |view, _| view.detail_scroll()), (0, 5));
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
