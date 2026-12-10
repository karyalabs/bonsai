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
