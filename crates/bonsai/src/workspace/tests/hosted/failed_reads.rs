//! A pull request's conversation and where its reviews stand, when the
//! read of either fails, against a fake of every host: each is read again
//! by itself after a while, later each time, as the list, the checks and
//! the line comments are; what already shows stays, under a line saying
//! it wasn't updated and why; and a host that won't have it isn't asked
//! over and over.

use bonsai_providers::{ProviderKind, ReviewState};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{Fake, api, on_each_host, open_pulls};
use super::open_requests::{asked, settle};
use crate::hosted::{Conversation, HostedView, ReviewerStates};

/// Where `kind` is asked for pull request 1's conversation.
fn conversation_path(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::GitHub | ProviderKind::Gitea => "/issues/1/comments",
        ProviderKind::GitLab => "/merge_requests/1/notes",
        ProviderKind::Bitbucket => "/pullrequests/1/comments",
        ProviderKind::AzureDevOps => "/pullRequests/1/threads",
    }
}

/// Where `kind` is asked where pull request 1's reviews stand: on
/// Bitbucket and Azure DevOps, for the pull request itself.
fn reviews_path(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::GitHub => "/pulls/1/requested_reviewers",
        ProviderKind::GitLab => "/merge_requests/1/reviewers",
        ProviderKind::Bitbucket => "/pullrequests/1",
        ProviderKind::Gitea => "/pulls/1/reviews",
        ProviderKind::AzureDevOps => "/pullRequests/1",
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

/// Checks that `got` reads of the conversation's `path` are `want`
/// reads of the conversation. Bitbucket and Azure DevOps list the
/// comments on the diff's lines at the same place, and those are read
/// with the conversation: there each read may be two (one, when both
/// go out at once and share the answer).
#[track_caller]
fn assert_reads(kind: ProviderKind, got: usize, want: usize) {
    if matches!(kind, ProviderKind::Bitbucket | ProviderKind::AzureDevOps) {
        assert!(
            (want..=2 * want).contains(&got),
            "{kind:?}: {got} for {want}"
        );
    } else {
        assert_eq!(got, want, "{kind:?}");
    }
}

fn comments(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Option<usize> {
    view.read_with(cx, |view, _| match view.conversation(1) {
        Some(Conversation::Loaded(comments)) => Some(comments.len()),
        _ => None,
    })
}

fn stale(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.conversation_stale(1).map(str::to_owned))
}

fn a_conversation_that_failed_to_load_is_read_again(cx: &mut TestAppContext, kind: ProviderKind) {
    let path = conversation_path(kind);
    let fake = Fake::new(kind);
    // Offline for the conversation as the pull request opens.
    fake.host.fail(path, 1000, 0, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert!(
        view.read_with(cx, |view, _| matches!(
            view.conversation(1),
            Some(Conversation::Failed(_))
        )),
        "{kind:?}"
    );
    // Not asked again at once: after twice 20 seconds.
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(30));
    assert_eq!(reads(cx, &fake, kind, path), 0);
    // Still offline then: asked once, and later the next time.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(11));
    assert_reads(kind, reads(cx, &fake, kind, path), 1);
    assert_eq!(comments(&view, cx), None);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    assert_eq!(reads(cx, &fake, kind, path), 0);
    // Back online: the conversation comes in by itself. Before, it stayed
    // failed until Reload.
    fake.host.recover();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(40));
    assert_reads(kind, reads(cx, &fake, kind, path), 1);
    assert_eq!(comments(&view, cx), Some(1), "{kind:?}");
    assert_eq!(stale(&view, cx), None);
    // And nothing more is asked once it is in.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(600));
    assert_eq!(reads(cx, &fake, kind, path), 0);
}
on_each_host!(a_conversation_that_failed_to_load_is_read_again);

fn a_conversation_shown_stays_and_says_it_wasnt_updated(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let path = conversation_path(kind);
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_eq!(comments(&view, cx), Some(1));
    assert!(cx.debug_bounds("hosted.conversation.stale").is_none());
    // The host is down as it's read again: the comment stays, under why
    // it wasn't updated.
    fake.host.fail(path, 1000, 502, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(comments(&view, cx), Some(1));
    let why = stale(&view, cx).expect("the conversation says it wasn't updated");
    assert!(why.contains("502"), "{why}");
    assert!(cx.debug_bounds("hosted.conversation.stale").is_some());
    // Read again by itself after a while, and the line goes.
    fake.host.recover();
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    assert_reads(kind, reads(cx, &fake, kind, path), 1);
    assert_eq!(comments(&view, cx), Some(1));
    assert_eq!(stale(&view, cx), None);
    assert!(cx.debug_bounds("hosted.conversation.stale").is_none());
    // A host that won't have it isn't asked over and over: the line says
    // why, and stays until a read works.
    fake.host.fail(path, 1000, 404, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert!(stale(&view, cx).is_some());
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(600));
    assert_eq!(reads(cx, &fake, kind, path), 0);
    fake.host.recover();
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(stale(&view, cx), None);
}
on_each_host!(a_conversation_shown_stays_and_says_it_wasnt_updated);

fn reviews_that_failed_to_load_are_read_again(cx: &mut TestAppContext, kind: ProviderKind) {
    let path = reviews_path(kind);
    let fake = Fake::new(kind);
    fake.change(|world| world.approved = true);
    // Offline for the reviews as the pull request opens.
    fake.host.fail(path, 1000, 0, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let read = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| match view.reviewer_states(1) {
            Some(ReviewerStates::Loaded(Some(states))) => {
                Some(states.iter().map(|status| status.state).collect::<Vec<_>>())
            }
            _ => None,
        })
    };
    let stale = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.reviewers_stale(1).is_some())
    };
    // The reviewers show as the pull request lists them, under a line
    // saying where their reviews stand wasn't read.
    assert_eq!(read(cx), None, "{kind:?}");
    assert!(stale(cx), "{kind:?}");
    assert!(cx.debug_bounds("hosted.reviewers.stale").is_some());
    // Back online: read by itself after a while. Before, they were never
    // asked for again, and showed as if nobody had reviewed.
    fake.host.recover();
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    assert!(reads(cx, &fake, kind, path) >= 1);
    assert_eq!(read(cx), Some(vec![ReviewState::Approved]), "{kind:?}");
    assert!(!stale(cx));
    assert!(cx.debug_bounds("hosted.reviewers.stale").is_none());
    // And nothing more is asked once they are in.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(600));
    assert_eq!(reads(cx, &fake, kind, path), 0);
}
on_each_host!(reviews_that_failed_to_load_are_read_again);

/// A host that goes on refusing (500 every time) is asked again later
/// and later, up to every five minutes; and no longer once the window
/// has been behind others for half an hour, as the checks stop being
/// read then. Before, it was asked every five minutes for as long as
/// Bonsai was left open. The read is made as the window comes back.
fn a_part_that_keeps_failing_isnt_read_once_long_behind(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let path = conversation_path(kind);
    let fake = Fake::new(kind);
    fake.host.fail(path, 100_000, 500, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    // In front: asked again after 40 s, 80 s, 160 s, then every five
    // minutes, for as long as it fails.
    cx.update(|window, _| window.activate_window());
    settle(cx);
    fake.host.take();
    let mut asked = Vec::new();
    for _ in 0..12 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(100));
        asked.push(reads(cx, &fake, kind, path));
    }
    // 20 minutes: at 40 s, 2 min, 4 min 40 s, 9 min 40 s, 14 min 40 s
    // and 19 min 40 s.
    assert_reads(kind, asked.iter().sum::<usize>(), 6);
    // Behind other windows: still asked for half an hour.
    cx.deactivate_window();
    settle(cx);
    let mut behind = 0;
    for _ in 0..6 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(290));
        behind += reads(cx, &fake, kind, path);
    }
    assert!(behind >= 4, "{kind:?}: asked {behind} times while behind");
    // Past half an hour behind, not at all.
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
    // Back in front, with the host mended: read at once.
    fake.host.recover();
    fake.host.take();
    cx.update(|window, _| window.activate_window());
    assert_reads(kind, reads(cx, &fake, kind, path), 1);
    assert_eq!(comments(&view, cx), Some(1), "{kind:?}");
}
on_each_host!(a_part_that_keeps_failing_isnt_read_once_long_behind);

/// Reviews a sign-in is refused for aren't asked for again by
/// themselves: asking again can't help until it is mended.
fn reviews_refused_for_the_sign_in_are_not_read_again(cx: &mut TestAppContext, kind: ProviderKind) {
    // Bitbucket's and Azure DevOps's reviews come with the pull request
    // itself, which other parts ask for too.
    if matches!(kind, ProviderKind::Bitbucket | ProviderKind::AzureDevOps) {
        return;
    }
    let path = reviews_path(kind);
    let fake = Fake::new(kind);
    // The sign-in is refused for the reviews as the pull request opens.
    fake.host.fail(path, 100_000, 401, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let first = reads(cx, &fake, kind, path);
    assert!(first >= 1, "{kind:?}: the reviews are asked for");
    assert_eq!(
        view.read_with(cx, |view, _| view.reviewer_states(1).cloned()),
        Some(ReviewerStates::Loaded(None)),
        "{kind:?}"
    );
    // No timer waits to ask again, and nothing does.
    assert_eq!(
        view.read_with(cx, |view, _| view.part_retries_waiting()),
        0,
        "{kind:?}"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3_600));
    assert_eq!(reads(cx, &fake, kind, path), 0, "{kind:?}");
}
on_each_host!(reviews_refused_for_the_sign_in_are_not_read_again);

/// Another repository or account ends the waits to read the old one's
/// parts again.
#[gpui_kit::test]
fn another_account_cancels_the_reads_waiting_to_be_made_again(cx: &mut TestAppContext) {
    use crate::accounts::{Accounts, accounts_path};

    let kind = ProviderKind::GitHub;
    let path = conversation_path(kind);
    let fake = Fake::new(kind);
    fake.host.fail(path, 100_000, 502, &[]);
    let mut kept = None;
    let (workspace, cx, dir) = super::open_requests::open_repository_as(
        cx,
        super::hosts::remote(kind),
        |root, store| {
            super::hosts::sign_in(kind, root, store);
            kept = Some(store.clone());
        },
        &fake.host,
    );
    cx.dispatch_action(crate::commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    // The conversation failed, and waits to be read again.
    assert!(view.read_with(cx, |view, _| view.part_retries_waiting()) >= 1);
    // Signed out: the repository is no longer this account's to read.
    let root = dir.path().canonicalize().unwrap();
    let mut accounts = Accounts::load(accounts_path(&root), kept.unwrap());
    let key = accounts.list()[0].key();
    accounts.remove(&key).unwrap();
    view.update(cx, HostedView::activate);
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.part_retries_waiting()), 0);
    assert_eq!(stale(&view, cx), None);
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3_600));
    assert_eq!(reads(cx, &fake, kind, path), 0);
}
