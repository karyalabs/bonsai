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
use crate::hosted::{DetailSection, Files};

/// Files `range` of pull request 1 as `kind` lists them, each with no
/// lines to read; `more` says in the page that another follows, on the
/// hosts whose pages say so themselves.
fn page(kind: ProviderKind, range: std::ops::Range<usize>, more: bool) -> String {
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
fn routes(kind: ProviderKind) -> (&'static str, &'static str, &'static str) {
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
    assert_eq!(shown, MOST_CHANGED_FILES);
    assert!(view.read_with(cx, |view, _| view.has_more_files(1)));
    assert!(cx.debug_bounds("hosted.files.more").is_some());
    // As many pages as hold that many files, and no more.
    let pages = fake
        .host
        .take()
        .iter()
        .filter(|seen| seen.url().contains("/merge_requests/1/diffs"))
        .count();
    assert_eq!(pages, MOST_CHANGED_FILES / 100);
}
