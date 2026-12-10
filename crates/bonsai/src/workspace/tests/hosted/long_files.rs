//! A pull request that changes more files than one page of a host's list
//! holds, against a fake of every host, each paging in its own way:
//! GitHub, GitLab and Gitea by a `Link` header, Bitbucket by the page's
//! `next`, Azure DevOps by `$skip`. All of the files show, and a pull
//! request with more than are read says so.

use bonsai_providers::{MOST_CHANGED_FILES, ProviderKind};
use gpui_kit::TestAppContext;

use super::hosts::{Fake, api, on_each_host, open_pulls};
use super::open_requests::{Host, settle};
use super::parity::assert_no_error;
use crate::hosted::{DetailSection, Files, HostedView};

/// Files `range` of pull request 1 as `kind` lists them, each with no
/// lines to read; `more` says in the page that another follows, on the
/// hosts whose pages say so themselves.
pub(super) fn page(kind: ProviderKind, range: std::ops::Range<usize>, more: bool) -> String {
    let end = range.end;
    let files: Vec<String> = range
        .map(|n| match kind {
            ProviderKind::GitHub => format!(
                r#"{{"filename":"src/f{n}.rs","status":"modified","additions":1,"deletions":1}}"#
            ),
            ProviderKind::GitLab => format!(
                r#"{{"old_path":"src/f{n}.rs","new_path":"src/f{n}.rs","new_file":false,"renamed_file":false,"deleted_file":false,"diff":""}}"#
            ),
            ProviderKind::Bitbucket => format!(
                r#"{{"status":"modified","lines_added":1,"lines_removed":1,"old":{{"path":"src/f{n}.rs"}},"new":{{"path":"src/f{n}.rs"}}}}"#
            ),
            ProviderKind::Gitea => format!(
                r#"{{"filename":"src/f{n}.rs","status":"changed","additions":1,"deletions":1}}"#
            ),
            // Moved alone: the one blob on both sides isn't read.
            ProviderKind::AzureDevOps => format!(
                r#"{{"changeTrackingId":{id},"changeId":{id},"item":{{"objectId":"b{n}","originalObjectId":"b{n}","path":"/src/f{n}.rs"}},"changeType":"rename","originalPath":"/old/f{n}.rs"}}"#,
                id = n + 1
            ),
        })
        .collect();
    let files = files.join(",");
    match kind {
        ProviderKind::Bitbucket if more => format!(
            r#"{{"values":[{files}],"next":"{}/pullrequests/1/diffstat?page=2&pagelen=100"}}"#,
            api(kind)
        ),
        ProviderKind::Bitbucket => format!(r#"{{"values":[{files}]}}"#),
        ProviderKind::AzureDevOps if more => {
            format!(r#"{{"changeEntries":[{files}],"nextSkip":{end},"nextTop":100}}"#)
        }
        ProviderKind::AzureDevOps => format!(r#"{{"changeEntries":[{files}]}}"#),
        _ => format!("[{files}]"),
    }
}

/// Where `kind` lists pull request 1's files, what its second page is
/// asked for by, and what in a first page's URL says it is one.
pub(super) fn routes(kind: ProviderKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        ProviderKind::GitHub => (
            "/pulls/1/files",
            "/pulls/1/files?page=2&per_page=100",
            "/pulls/1/files?per_page",
        ),
        ProviderKind::GitLab => (
            "/merge_requests/1/diffs",
            "/merge_requests/1/diffs?page=2&per_page=100",
            "/merge_requests/1/diffs?per_page",
        ),
        ProviderKind::Bitbucket => (
            "/pullrequests/1/diffstat",
            "/pullrequests/1/diffstat?page=2",
            "",
        ),
        ProviderKind::Gitea => (
            "/pulls/1/files",
            "/pulls/1/files?page=2&limit=50",
            "/pulls/1/files?limit",
        ),
        ProviderKind::AzureDevOps => ("/pullRequests/1/iterations/1/changes", "$skip=100", ""),
    }
}

/// Gives `host` a pull request 1 of 130 files, 100 on the first page of
/// them.
fn publish_two_pages(kind: ProviderKind, host: &Host) {
    let (first, second, first_url) = routes(kind);
    host.set(first, page(kind, 0..100, true));
    host.set_first(second, page(kind, 100..130, false));
    if !first_url.is_empty() {
        host.link(first_url, format!(r#"<{}{second}>; rel="next""#, api(kind)));
    }
}

fn shows_every_file_of_a_long_pull_request(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    publish_two_pages(kind, &fake.host);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_no_error(&view, cx);
    let files = view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!(files.len(), 130, "{kind:?}");
    assert_eq!(files[0].path, "src/f0.rs");
    assert_eq!(files[129].path, "src/f129.rs");
    // They are all there are: nothing says otherwise.
    assert!(!view.read_with(cx, |view, _| view.has_more_files(1)));
    assert!(cx.debug_bounds("hosted.files.more").is_none());
}
on_each_host!(shows_every_file_of_a_long_pull_request);

/// A pull request with more files than are read shows the ones that
/// were, and says they aren't all of them.
#[gpui_kit::test]
fn says_when_not_all_files_are_shown(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitLab;
    let fake = Fake::new(kind);
    // Every page says another follows it: a merge request without end.
    let (first, _, _) = routes(kind);
    let pages = MOST_CHANGED_FILES / 100;
    let key = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let next = |n: usize| {
        format!(
            r#"<{}/merge_requests/1/diffs?page={n}&per_page=100>; rel="next""#,
            api(kind)
        )
    };
    fake.host.set(first, page(kind, 0..100, false));
    fake.host.link("/merge_requests/1/diffs?per_page", next(2));
    for n in 2..=pages + 1 {
        let at = key(format!("/merge_requests/1/diffs?page={n}&"));
        fake.host
            .set_first(at, page(kind, (n - 1) * 100..n * 100, false));
        fake.host.link(at, next(n + 1));
    }
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_no_error(&view, cx);
    let shown = view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files.len(),
        other => panic!("{other:?}"),
    });
    assert_eq!(shown, MOST_CHANGED_FILES);
    assert!(view.read_with(cx, |view, _| view.has_more_files(1)));
    assert!(cx.debug_bounds("hosted.files.more").is_some());
    // As many pages as hold that many files, and no more.
    let asked = fake
        .host
        .take()
        .iter()
        .filter(|seen| seen.url().contains("/merge_requests/1/diffs"))
        .count();
    assert_eq!(asked, pages);
}

/// A server that answers its first page whatever page is asked for, and
/// says each time that another follows: the files show once, and say
/// they aren't all. Before, the same hundred showed ten times over.
#[gpui_kit::test]
fn shows_a_page_once_when_the_server_repeats_it(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitLab;
    let fake = Fake::new(kind);
    let (first, _, _) = routes(kind);
    fake.host.set(first, page(kind, 0..100, false));
    fake.host.link(
        first,
        format!(
            r#"<{}/merge_requests/1/diffs?page=2&per_page=100>; rel="next""#,
            api(kind)
        ),
    );
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_no_error(&view, cx);
    let shown = view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files.len(),
        other => panic!("{other:?}"),
    });
    assert_eq!(shown, 100);
    assert!(view.read_with(cx, |view, _| view.has_more_files(1)));
    let asked = fake
        .host
        .take()
        .iter()
        .filter(|seen| seen.url().contains("/merge_requests/1/diffs"))
        .count();
    assert_eq!(asked, 2);
}

/// What in a second page's address says it is one, on each host.
fn second_page(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::AzureDevOps => "$skip=100",
        _ => "page=2",
    }
}

/// A pull request whose second page of files isn't answered shows the
/// first page's, and says the rest couldn't be read and why. Before, the
/// whole read failed, and the files already read were thrown away.
fn shows_the_files_read_when_a_later_page_fails(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    publish_two_pages(kind, &fake.host);
    let (first, _, _) = routes(kind);
    fake.host.fail_holding(first, second_page(kind), 1000, 502);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let shown = view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files.len(),
        other => panic!("{kind:?}: {other:?}"),
    });
    assert_eq!(shown, 100, "{kind:?}");
    assert!(view.read_with(cx, |view, _| view.has_more_files(1)));
    let why = view
        .read_with(cx, |view, _| {
            view.files_short(1).and_then(|short| short.unread.clone())
        })
        .unwrap_or_else(|| panic!("{kind:?}: the files say why the rest weren't read"));
    assert!(why.contains("502"), "{kind:?}: {why}");
    assert!(cx.debug_bounds("hosted.files.more").is_some());
    // Reload reads them again: all of them, once the host answers.
    fake.host.recover();
    view.update(cx, HostedView::reload);
    settle(cx);
    let shown = view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files.len(),
        other => panic!("{kind:?}: {other:?}"),
    });
    assert_eq!(shown, 130, "{kind:?}");
    assert!(view.read_with(cx, |view, _| view.files_short(1).is_none()));
    assert!(cx.debug_bounds("hosted.files.more").is_none());
}
on_each_host!(shows_the_files_read_when_a_later_page_fails);

/// A sign-in refused part-way still fails the files.
#[gpui_kit::test]
fn a_sign_in_refused_on_a_later_page_fails_the_files(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    publish_two_pages(kind, &fake.host);
    let (first, _, _) = routes(kind);
    fake.host.fail_holding(first, "page=2", 1000, 401);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    view.read_with(cx, |view, _| {
        assert!(
            matches!(view.files(1), Some(Files::Failed(_))),
            "{:?}",
            view.files(1)
        );
    });
}

/// Gitea's lines come from the pull request's diff: with the list cut
/// short and the diff unanswered too, the files read show without lines,
/// and say so.
#[gpui_kit::test]
fn says_when_the_files_shown_have_no_lines_for_a_read_that_failed(cx: &mut TestAppContext) {
    let kind = ProviderKind::Gitea;
    let fake = Fake::new(kind);
    publish_two_pages(kind, &fake.host);
    let (first, _, _) = routes(kind);
    fake.host.fail_holding(first, "page=2", 1000, 503);
    fake.host.fail("/pulls/1.diff", 1000, 503, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let short = view
        .read_with(cx, |view, _| view.files_short(1).cloned())
        .expect("the files say what they lack");
    assert!(short.more && short.unread.is_some(), "{short:?}");
    assert!(
        short
            .lines_unread
            .as_deref()
            .is_some_and(|why| why.contains("503")),
        "{short:?}"
    );
    assert!(cx.debug_bounds("hosted.files.more").is_some());
    assert!(cx.debug_bounds("hosted.files.lines-unread").is_some());
}

/// Where `kind` lists the open pull requests, and pull request 1 alone.
fn pull_routes(kind: ProviderKind) -> (&'static str, &'static str) {
    match kind {
        ProviderKind::GitHub | ProviderKind::Gitea => ("/pulls?state=open", "/pulls/1"),
        ProviderKind::GitLab => ("/merge_requests?state=opened", "/merge_requests/1"),
        ProviderKind::Bitbucket => ("/pullrequests?", "/pullrequests/1"),
        ProviderKind::AzureDevOps => ("searchCriteria.status=active", "/pullRequests/1"),
    }
}

/// Has `host` hold pull request 1 as `edit` makes it of the one a fake
/// of `kind` starts with.
fn publish_pull(kind: ProviderKind, host: &Host, edit: impl Fn(String) -> String) {
    let pull = edit(super::hosts::pull(kind, "open"));
    let (list, one) = pull_routes(kind);
    host.set(list, super::hosts::list(kind, std::slice::from_ref(&pull)));
    host.set(one, pull);
}

/// How many times pull request 1's files were asked for since the last
/// look, once everything started is done.
fn file_reads(cx: &mut gpui_kit::VisualTestContext, kind: ProviderKind, host: &Host) -> usize {
    settle(cx);
    let (files, _, _) = routes(kind);
    host.take()
        .iter()
        .filter(|seen| {
            seen.url()
                .split('?')
                .next()
                .is_some_and(|path| path.ends_with(files))
        })
        .count()
}

/// A pull request's files are read again for a new head commit and on
/// Reload, and not each time the list is read or the pull request is
/// said to be updated (a comment, a label): before, coming back to the
/// window read every file of a large pull request again, to show the
/// same ones. The line comments beside them are still read each time.
fn reads_the_files_again_only_for_a_new_head_or_reload(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 1, "{kind:?}");
    let file = view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files[0].clone(),
        other => panic!("{kind:?}: {other:?}"),
    });
    // Viewed on this Mac, where the host doesn't keep that.
    let local = !view.read_with(cx, |view, _| view.viewed_on_host(1));
    if local {
        view.update(cx, |view, cx| view.set_viewed(1, &file, true, cx));
    }
    assert_eq!(view.read_with(cx, |view, _| view.line_comments(1).len()), 0);
    let now = std::time::Instant::now();
    let later = |minutes: u64| now + std::time::Duration::from_secs(61 * minutes);

    // Grace comments on a line, which updates the pull request; back at
    // the window a while later the list is read again.
    fake.change(|world| {
        world.start_thread("grace", Some(2), None, "Why 2?");
    });
    publish_pull(kind, &fake.host, |pull| {
        pull.replace("2026-11-12T09:00:00", "2026-11-13T09:00:00")
    });
    fake.host.take();
    view.update(cx, |view, cx| view.window_activated_at(later(1), cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 0, "{kind:?}: updated");
    // Her comment shows all the same, and the file is still viewed:
    // neither waits for the files to be read again.
    assert_eq!(
        view.read_with(cx, |view, _| view.line_comments(1).len()),
        1,
        "{kind:?}"
    );
    if local {
        assert!(view.read_with(cx, |view, _| view.is_viewed(1, &file)));
    }
    // And again with nothing new at all.
    view.update(cx, |view, cx| view.window_activated_at(later(2), cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 0, "{kind:?}: listed");

    // A push: the files are another commit's.
    publish_pull(kind, &fake.host, |pull| pull.replace("abc1", "abc2"));
    view.update(cx, |view, cx| view.window_activated_at(later(3), cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 1, "{kind:?}: pushed");
    view.update(cx, |view, cx| view.window_activated_at(later(4), cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 0, "{kind:?}: listed");

    // Reload reads them whatever the commit.
    view.update(cx, HostedView::reload);
    assert_eq!(file_reads(cx, kind, &fake.host), 1, "{kind:?}: reload");
}
on_each_host!(reads_the_files_again_only_for_a_new_head_or_reload);

/// Files that couldn't be read are tried again once the list is read,
/// as before: they aren't left failed until the next push.
#[gpui_kit::test]
fn files_that_failed_are_read_again_with_the_list(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    let (files, _, _) = routes(kind);
    fake.host.fail(files, 1000, 502, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 1);
    view.read_with(cx, |view, _| {
        assert!(matches!(view.files(1), Some(Files::Failed(_))));
    });
    // Not over and over while nothing else is read.
    assert_eq!(file_reads(cx, kind, &fake.host), 0);
    fake.host.recover();
    let later = std::time::Instant::now() + std::time::Duration::from_secs(61);
    view.update(cx, |view, cx| view.window_activated_at(later, cx));
    assert_eq!(file_reads(cx, kind, &fake.host), 1);
    view.read_with(cx, |view, _| {
        assert!(matches!(view.files(1), Some(Files::Loaded(_))));
    });
}

/// A pull request with more commits than are read says so over the
/// ones that show, as its files do. Before, the list was cut at a
/// thousand without a word.
#[gpui_kit::test]
fn says_when_not_all_commits_are_shown(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitLab;
    let fake = Fake::new(kind);
    let commits = |range: std::ops::Range<usize>| {
        let commits: Vec<String> = range
            .map(|n| {
                format!(
                    r#"{{"id":"c{n}","title":"Commit {n}","message":"Commit {n}","author_name":"Grace","authored_date":"2026-11-10T09:00:00Z","web_url":null}}"#
                )
            })
            .collect();
        format!("[{}]", commits.join(","))
    };
    fake.host.set("/merge_requests/1/commits", commits(0..3));
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, |view, cx| view.show_section(DetailSection::Commits, cx));
    settle(cx);
    assert_no_error(&view, cx);
    assert!(!view.read_with(cx, |view, _| view.has_more_commits(1)));
    assert!(cx.debug_bounds("hosted.commits.more").is_none());

    // Every page says another follows it: ten are read.
    fake.host.set("/merge_requests/1/commits", commits(0..100));
    fake.host.link(
        "/merge_requests/1/commits",
        format!(
            r#"<{}/merge_requests/1/commits?page=2&per_page=100>; rel="next""#,
            api(kind)
        ),
    );
    view.update(cx, HostedView::reload);
    settle(cx);
    let shown = view.read_with(cx, |view, _| match view.commits(1) {
        Some(crate::hosted::Commits::Loaded(commits)) => commits.len(),
        other => panic!("{other:?}"),
    });
    assert_eq!(shown, 1000);
    assert!(view.read_with(cx, |view, _| view.has_more_commits(1)));
    assert!(cx.debug_bounds("hosted.commits.more").is_some());
}
