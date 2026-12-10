//! A pull request's commits fetched quietly as it is opened, against a
//! fake of every host and a repository beside the local one that Git
//! reaches in the remote's place: a file the host sent no diff for gets
//! one, a commit no branch holds opens in History, and what changed
//! since a review can be compared, all without a checkout.

use std::path::{Path, PathBuf};

use bonsai_providers::ProviderKind;
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{Fake, on_each_host, open_pulls};
use super::long_files::{page, routes};
use super::open_requests::settle;
use super::{Section, git};
use crate::hosted::{Commits, DetailSection, FetchPullHeads, Files, HostedView, LocalHead};

/// What the host's repository holds of pull request 1: its first commit
/// and its head.
struct Pushed {
    first: String,
    head: String,
}

/// Pushes pull request 1 to the repository Git reaches in the remote's
/// place, from a clone of its own, so none of it is in the local one:
/// `main` gets `src/f0.rs` and a picture, and moves on; the branch
/// `feature` changes both in two commits, and is the head the host
/// keeps a ref for.
fn push_pull(root: &Path) -> Pushed {
    let upstream = root.join("upstream.git");
    let other = root.join("other");
    git(root, &["clone", "-q", upstream.to_str().unwrap(), "other"]);
    let write = |file: &str, text: &[u8]| {
        let path = other.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let commit = |message: &str| {
        git(&other, &["add", "--all"]);
        git(&other, &["commit", "-q", "-m", message]);
        git(&other, &["rev-parse", "HEAD"])
    };
    let lines = (1..=20)
        .map(|n| format!("line {n}\n"))
        .collect::<Vec<_>>()
        .concat();
    write("src/f0.rs", lines.as_bytes());
    write("src/f1.rs", &[0, 159, 146, 150, 0]);
    commit("Add files");
    git(&other, &["switch", "-q", "-c", "feature"]);
    write(
        "src/f0.rs",
        lines.replace("line 7\n", "changed\n").as_bytes(),
    );
    let first = commit("Change line 7");
    write("src/f1.rs", &[0, 1, 2, 0]);
    let head = commit("Change the picture");
    git(&other, &["switch", "-q", "main"]);
    write("later.txt", b"later\n");
    commit("Move main on");
    git(
        &other,
        &[
            "push",
            "-q",
            "origin",
            "main",
            "feature",
            "feature:refs/pull/1/head",
            "feature:refs/merge-requests/1/head",
        ],
    );
    Pushed { first, head }
}

fn local(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().canonicalize().unwrap().join("engine")
}

/// Opens pull request 1 of a fake `kind`, whose head is the commit
/// pushed and whose two files the host sends no lines for.
fn open(
    cx: &mut TestAppContext,
    kind: ProviderKind,
    fetches: bool,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
    gpui_kit::Entity<HostedView>,
    &mut VisualTestContext,
    tempfile::TempDir,
    Pushed,
    Fake,
) {
    let fake = Fake::new(kind);
    fake.host.set(routes(kind).0, page(kind, 0..2, false));
    let (workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    let pushed = push_pull(&dir.path().canonicalize().unwrap());
    // The host names the head by its real hash from now on.
    fake.host.rename("abc1", &pushed.head);
    if fetches {
        cx.update(|_, cx| cx.set_global(FetchPullHeads));
    }
    view.update(cx, HostedView::reload);
    settle(cx);
    (workspace, view, cx, dir, pushed, fake)
}

fn files(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) -> Vec<Option<String>> {
    view.read_with(cx, |view, _| match view.files(1) {
        Some(Files::Loaded(files)) => files.iter().map(|file| file.patch.clone()).collect(),
        other => panic!("{other:?}"),
    })
}

/// Before, nothing fetched a pull request until it was checked out, and
/// a file the host sent no diff for said "No diff here".
fn an_opened_pull_request_is_fetched_and_its_missing_diff_made(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let (_workspace, view, cx, dir, pushed, _fake) = open(cx, kind, true);
    let local = local(&dir);
    let refs = |cx: &mut VisualTestContext| {
        let _ = cx;
        git(
            &local,
            &["for-each-ref", "refs/heads", "refs/remotes", "refs/tags"],
        )
    };
    // Its head and its base branch's tip are here, at hidden refs: no
    // branch was made or moved, the remote's included, and nothing was
    // checked out.
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Here {
            base: Some("refs/bonsai/pull/1/base".to_owned())
        }),
        "{kind:?}"
    );
    assert_eq!(
        git(&local, &["rev-parse", "refs/bonsai/pull/1/head"]),
        pushed.head
    );
    let branches = refs(cx);
    assert!(!branches.contains(&pushed.head), "{kind:?}: {branches}");
    assert!(!branches.contains("feature"), "{kind:?}: {branches}");
    assert_eq!(git(&local, &["status", "--porcelain"]), "");

    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    let patches = files(&view, cx);
    let patch = patches[0].as_deref().expect("src/f0.rs has its lines");
    assert!(patch.starts_with("@@ -4,7 +4,7 @@"), "{kind:?}: {patch}");
    assert!(patch.contains("\n-line 7\n+changed\n"), "{kind:?}: {patch}");
    // The picture has no lines, and says so rather than point away.
    assert_eq!(patches[1], None, "{kind:?}");
    assert_eq!(
        view.read_with(cx, |view, _| view.no_diff_note(1, "src/f1.rs")),
        "No lines to show: a binary file, or one only renamed or with its mode changed."
    );
    // A line of the diff made here takes a comment like any other.
    view.update(cx, |view, cx| view.select_lines("src/f0.rs", 5, 5, cx));
    let target = view.read_with(cx, |view, _| view.line_target().cloned());
    assert_eq!(
        target.and_then(|target| target.new_line),
        Some(7),
        "{kind:?}"
    );

    // Shown again, nothing is fetched again while the host names the
    // same head: what the remote has there since doesn't come.
    let upstream = dir.path().canonicalize().unwrap().join("upstream.git");
    for name in [
        "refs/heads/feature",
        "refs/pull/1/head",
        "refs/merge-requests/1/head",
    ] {
        git(&upstream, &["update-ref", name, &pushed.first]);
    }
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        git(&local, &["rev-parse", "refs/bonsai/pull/1/head"]),
        pushed.head,
        "{kind:?}: fetched a second time for one head"
    );
    assert!(
        files(&view, cx)[0].is_some(),
        "{kind:?}: the diff is made again"
    );
}
on_each_host!(an_opened_pull_request_is_fetched_and_its_missing_diff_made);

/// Without the app's leave nothing is fetched: tests, whose remotes name
/// real hosts, never reach for them.
#[gpui_kit::test]
fn nothing_is_fetched_unless_the_app_says_so(cx: &mut TestAppContext) {
    let (_workspace, view, cx, dir, _pushed, _fake) = open(cx, ProviderKind::GitHub, false);
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        None
    );
    assert_eq!(files(&view, cx), [None, None]);
    assert_eq!(git(&local(&dir), &["for-each-ref", "refs/bonsai/pull"]), "");
    assert_eq!(
        view.read_with(cx, |view, _| view.no_diff_note(1, "src/f0.rs")),
        "No diff here. Open in Browser to see this file."
    );
}

/// A head the remote doesn't have (a fork that is gone, a remote that
/// can't be reached) leaves everything as the host sent it.
#[gpui_kit::test]
fn a_pull_request_that_cant_be_fetched_stays_as_the_host_sent_it(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let fake = Fake::new(kind);
    fake.host.set(routes(kind).0, page(kind, 0..2, false));
    let (_workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    // The host's head is a commit the remote doesn't have.
    cx.update(|_, cx| cx.set_global(FetchPullHeads));
    view.update(cx, |view, cx| {
        view.reload(cx);
        view.show_section(DetailSection::Files, cx);
    });
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Missing)
    );
    assert_eq!(files(&view, cx), [None, None]);
    assert_eq!(git(&local(&dir), &["status", "--porcelain"]), "");
}

/// Before, a commit the local repository lacked opened the host, and
/// one no branch held never showed in History.
#[gpui_kit::test]
fn a_pull_requests_commit_opens_in_history_once_fetched(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (workspace, view, cx, _dir, pushed, fake) = open(cx, kind, true);
    fake.host.set(
        "/pulls/1/commits",
        format!(
            r#"[{{"sha":"{}","html_url":"https://github.com/ada/engine/commit/x","commit":{{"message":"Change line 7","author":{{"name":"Grace","date":"2026-11-16T09:00:00Z"}}}},"author":{{"login":"grace"}}}}]"#,
            pushed.first
        ),
    );
    view.update(cx, |view, cx| {
        view.reload(cx);
        view.show_section(DetailSection::Commits, cx);
    });
    settle(cx);
    let commit = view.read_with(cx, |view, _| match view.commits(1) {
        Some(Commits::Loaded(commits)) => commits[0].clone(),
        other => panic!("{other:?}"),
    });
    view.update(cx, |view, cx| view.open_commit(&commit, cx));
    settle(cx);
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::History
    );
    let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
    history.read_with(cx, |history, _| {
        let selected = history.selected_commits();
        assert_eq!(selected.len(), 1, "the commit is in the history shown");
        assert_eq!(selected[0].oid.as_str(), pushed.first);
    });
    history_says_what_it_includes(&workspace, &view, &commit, &pushed, cx);
}

/// Before, the history went on walking from the pull request's head
/// with nothing to say so, whatever was searched for or filtered after.
fn history_says_what_it_includes(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    view: &gpui_kit::Entity<HostedView>,
    commit: &bonsai_providers::PullCommit,
    pushed: &Pushed,
    cx: &mut VisualTestContext,
) {
    type Change =
        fn(&mut crate::history::HistoryView, &mut gpui_kit::Context<crate::history::HistoryView>);
    let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
    let shows = |cx: &mut VisualTestContext| {
        history.read_with(cx, |history, _| {
            (
                history.also_label(),
                history
                    .commits()
                    .iter()
                    .any(|c| c.oid.as_str() == pushed.first),
            )
        })
    };
    let open_again = |cx: &mut VisualTestContext| {
        cx.dispatch_action(crate::commands::ShowPullRequests);
        settle(cx);
        view.update(cx, |view, cx| view.open_commit(commit, cx));
        settle(cx);
        assert_eq!(
            shows(cx),
            (Some("Includes pull request #1".to_owned()), true)
        );
    };
    // A chip says so, and takes it away.
    assert_eq!(
        shows(cx),
        (Some("Includes pull request #1".to_owned()), true)
    );
    assert!(cx.debug_bounds("history.also").is_some());
    let remove = cx.debug_bounds("history.also.remove").unwrap();
    cx.simulate_click(remove.center(), gpui_kit::Modifiers::default());
    settle(cx);
    assert_eq!(shows(cx), (None, false));
    assert!(cx.debug_bounds("history.also").is_none());
    // Any other view of the history is of its scope alone.
    let changes: [(&str, Change); 5] = [
        ("no merges", |history, cx| history.set_no_merges(true, cx)),
        ("first parent", |history, cx| {
            history.set_first_parent(true, cx);
        }),
        ("tips and tags", |history, cx| {
            history.set_decorated_only(true, cx);
        }),
        ("a search", |history, cx| {
            history.set_search("author:grace", cx);
        }),
        ("a plain reveal", |history, cx| {
            let head = history.commits().last().unwrap().oid.clone();
            history.reveal(&head, cx);
        }),
    ];
    for (what, change) in changes {
        open_again(cx);
        history.update(cx, change);
        settle(cx);
        assert_eq!(shows(cx).0, None, "{what}");
        // Back to everything for the next.
        history.update(cx, |history, cx| {
            history.set_no_merges(false, cx);
            history.set_first_parent(false, cx);
            history.set_decorated_only(false, cx);
            history.set_search("", cx);
        });
        settle(cx);
    }
}

/// Before, what changed since a review could be compared only with
/// both commits in the local repository, so after a checkout.
#[gpui_kit::test]
fn since_last_review_works_once_the_head_is_fetched(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (_workspace, view, cx, _dir, pushed, fake) = open(cx, kind, true);
    fake.host.set(
        "/pulls/1/reviews",
        format!(
            r#"[{{"id":5,"user":{{"login":"ada","type":"User"}},"body":"","state":"COMMENTED","commit_id":"{}","submitted_at":"2026-11-12T15:00:00Z"}}]"#,
            pushed.first
        ),
    );
    view.update(cx, |view, cx| {
        view.reload(cx);
        view.show_section(DetailSection::Files, cx);
    });
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.since_last_review(1)),
        Some((pushed.first.clone(), pushed.head.clone()))
    );
}

/// Points the local repository's remote at `url` instead of the
/// repository beside it.
fn reach_remote_at(dir: &tempfile::TempDir, kind: ProviderKind, url: &str) {
    let root = dir.path().canonicalize().unwrap();
    let upstream = root.join("upstream.git");
    let local = local(dir);
    git(
        &local,
        &[
            "config",
            "--unset",
            &format!("url.{}.insteadOf", upstream.display()),
        ],
    );
    git(
        &local,
        &[
            "config",
            &format!("url.{url}.insteadOf"),
            super::hosts::remote(kind),
        ],
    );
}

fn one_commit(fake: &Fake, sha: &str) {
    fake.host.set(
        "/pulls/1/commits",
        format!(
            r#"[{{"sha":"{sha}","html_url":"https://github.com/ada/engine/commit/x","commit":{{"message":"Change line 7","author":{{"name":"Grace","date":"2026-11-16T09:00:00Z"}}}},"author":{{"login":"grace"}}}}]"#
        ),
    );
}

/// Before, nothing stopped the fetch of an opened pull request: with a
/// remote that takes the connection and never answers, it ran for as
/// long as Bonsai did, and a commit clicked meanwhile never opened.
#[gpui_kit::test]
fn a_fetch_that_stalls_is_given_up_and_a_waiting_commit_opens_in_the_browser(
    cx: &mut TestAppContext,
) {
    let kind = ProviderKind::GitHub;
    let (workspace, view, cx, dir, pushed, fake) = open(cx, kind, false);
    one_commit(&fake, &pushed.first);
    view.update(cx, |view, cx| {
        view.reload(cx);
        view.show_section(DetailSection::Commits, cx);
    });
    settle(cx);
    // A server that takes connections and never says a word.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("git://{}/engine.git", silent.local_addr().unwrap());
    reach_remote_at(&dir, kind, &address);
    cx.update(|_, cx| {
        cx.set_global(FetchPullHeads);
        cx.set_global(crate::hosted::PullFetchStall(
            std::time::Duration::from_millis(300),
        ));
    });
    let commit = view.read_with(cx, |view, _| match view.commits(1) {
        Some(Commits::Loaded(commits)) => commits[0].clone(),
        other => panic!("{other:?}"),
    });
    let started = std::time::Instant::now();
    view.update(cx, |view, cx| {
        // The fetch starts, and the commit is clicked while it runs.
        view.show_section(DetailSection::Commits, cx);
        assert_eq!(view.local_head(1), Some(&LocalHead::Fetching));
        view.open_commit(&commit, cx);
    });
    settle(cx);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "the fetch was stopped"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Missing)
    );
    // The commit isn't here and won't be: its page opens.
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/engine/commit/x")
    );
    assert_eq!(
        workspace.read_with(cx, |w, _| w.section()),
        Section::PullRequests
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.no_diff_note(1, "src/f0.rs")),
        "No diff here. Open in Browser to see this file."
    );
    drop(silent);
}

/// Before, a head that couldn't be fetched was never looked for again
/// in the session, though the remote was back a moment later.
#[gpui_kit::test]
fn a_head_that_couldnt_be_fetched_is_tried_once_more_when_opened_again(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (_workspace, view, cx, dir, pushed, _fake) = open(cx, kind, false);
    let root = dir.path().canonicalize().unwrap();
    let upstream = root.join("upstream.git");
    // The remote hasn't the pull request's head, for now.
    git(&upstream, &["update-ref", "-d", "refs/pull/1/head"]);
    cx.update(|_, cx| cx.set_global(FetchPullHeads));
    let look = |view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.select(1, cx);
            view.show_section(DetailSection::Files, cx);
        });
        settle(cx);
        view.read_with(cx, |view, _| view.local_head(1).cloned())
    };
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Missing)
    );
    // Shown again without being opened again, nothing is asked twice.
    git(&upstream, &["update-ref", "refs/pull/1/head", &pushed.head]);
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Missing)
    );
    // Opened again, it is fetched: the remote has it now.
    assert_eq!(
        look(&view, cx),
        Some(LocalHead::Here {
            base: Some("refs/bonsai/pull/1/base".to_owned())
        })
    );
}

/// Once more, not every time: a head that still can't be fetched is
/// left alone for the rest of the session.
#[gpui_kit::test]
fn a_head_is_tried_twice_at_most(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (_workspace, view, cx, dir, pushed, _fake) = open(cx, kind, false);
    let upstream = dir.path().canonicalize().unwrap().join("upstream.git");
    git(&upstream, &["update-ref", "-d", "refs/pull/1/head"]);
    cx.update(|_, cx| cx.set_global(FetchPullHeads));
    for _ in 0..2 {
        view.update(cx, |view, cx| {
            view.select(1, cx);
            view.show_section(DetailSection::Files, cx);
        });
        settle(cx);
        assert_eq!(
            view.read_with(cx, |view, _| view.local_head(1).cloned()),
            Some(LocalHead::Missing)
        );
    }
    // There now, but it was looked for twice already.
    git(&upstream, &["update-ref", "refs/pull/1/head", &pushed.head]);
    view.update(cx, |view, cx| {
        view.select(1, cx);
        view.show_section(DetailSection::Files, cx);
    });
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Missing)
    );
}

/// Before, the fetch of a pull request went on after another one was
/// chosen: fetches piled up behind whatever was clicked through.
#[gpui_kit::test]
fn choosing_another_pull_request_stops_the_fetch_of_the_first(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (_workspace, view, cx, dir, _pushed, _fake) = open(cx, kind, false);
    let local = local(&dir);
    cx.update(|_, cx| cx.set_global(FetchPullHeads));
    view.update(cx, |view, cx| {
        view.show_section(DetailSection::Files, cx);
        assert_eq!(view.local_head(1), Some(&LocalHead::Fetching));
        // Another one is chosen before the fetch has run.
        view.select(2, cx);
        assert_eq!(view.local_head(1), None);
    });
    settle(cx);
    assert_eq!(
        git(&local, &["for-each-ref", "refs/bonsai/pull"]),
        "",
        "the fetch that was stopped brought nothing"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        None
    );
    // Chosen again, it is fetched as if for the first time.
    view.update(cx, |view, cx| {
        view.select(1, cx);
        view.show_section(DetailSection::Files, cx);
    });
    settle(cx);
    assert!(matches!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Here { .. })
    ));
}

/// Before, when the base branch couldn't be fetched, a file's diff was
/// made from the remote's branch as it was last seen here: old, so the
/// diff showed changes that weren't the pull request's.
#[gpui_kit::test]
fn a_diff_isnt_made_from_a_base_that_couldnt_be_fetched(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (_workspace, view, cx, dir, _pushed, _fake) = open(cx, kind, false);
    let upstream = dir.path().canonicalize().unwrap().join("upstream.git");
    // The head is there; the base branch can't be fetched.
    git(&upstream, &["update-ref", "-d", "refs/heads/main"]);
    assert!(
        !git(&local(&dir), &["rev-parse", "refs/remotes/origin/main"]).is_empty(),
        "the remote's branch as last seen is still here"
    );
    cx.update(|_, cx| cx.set_global(FetchPullHeads));
    view.update(cx, |view, cx| view.show_section(DetailSection::Files, cx));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Here { base: None })
    );
    assert_eq!(files(&view, cx), [None, None]);
    assert_eq!(
        view.read_with(cx, |view, _| view.no_diff_note(1, "src/f0.rs")),
        "Bonsai couldn't fetch this pull request's base branch to make this file's diff. Open in Browser to see it."
    );
}

/// Before, the heads fetched for one repository's pull requests were
/// kept when the view turned to another repository, whose pull requests
/// have the same numbers.
#[gpui_kit::test]
fn another_repositorys_pull_requests_start_without_the_old_ones_heads(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitHub;
    let (_workspace, view, cx, dir, _pushed, _fake) = open(cx, kind, true);
    assert!(matches!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        Some(LocalHead::Here { .. })
    ));
    // Nothing more is fetched: the new remote is a real host's.
    cx.update(|_, cx| {
        cx.remove_global::<FetchPullHeads>();
    });
    git(
        &local(&dir),
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/ada/other.git",
        ],
    );
    cx.dispatch_action(crate::commands::Refresh);
    settle(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    settle(cx);
    view.update(cx, HostedView::activate);
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        None
    );
}

/// Bitbucket and Azure DevOps keep no ref of their own for a pull
/// request, and where a fork is comes with what the host says of the
/// merge. Before, a pull request from a fork was looked at before that
/// was in, and never again: its head was never fetched.
#[gpui_kit::test]
fn a_forks_head_is_fetched_once_the_host_says_where_the_fork_is(cx: &mut TestAppContext) {
    let kind = ProviderKind::AzureDevOps;
    let fake = Fake::new(kind);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    let root = dir.path().canonicalize().unwrap();
    let local = local(&dir);
    // Grace's fork, reached where the host says it is, with her branch
    // one commit past main.
    let fork = root.join("fork.git");
    std::fs::create_dir(&fork).unwrap();
    git(&fork, &["init", "-q", "--bare", "-b", "main"]);
    git(&local, &["switch", "-q", "-c", "graces-work"]);
    git(
        &local,
        &["commit", "-q", "--allow-empty", "-m", "Grace's work"],
    );
    let commit = git(&local, &["rev-parse", "HEAD"]);
    git(
        &local,
        &[
            "push",
            "-q",
            fork.to_str().unwrap(),
            "graces-work:refs/heads/feature",
        ],
    );
    git(&local, &["switch", "-q", "main"]);
    git(&local, &["branch", "-q", "-D", "graces-work"]);
    git(
        &local,
        &[
            "config",
            &format!("url.{}.insteadOf", fork.display()),
            "https://fabrikam@dev.azure.com/fabrikam/Fiber/_git/engine-fork",
        ],
    );
    // Her commit isn't here any more.
    git(&local, &["reflog", "expire", "--expire=now", "--all"]);
    git(&local, &["gc", "-q", "--prune=now"]);
    fake.host.rename("abc1", &commit);
    view.update(cx, HostedView::reload);
    settle(cx);
    cx.update(|_, cx| cx.set_global(FetchPullHeads));
    // Opened: the host is asked about its merge as it shows, and is
    // slow to say where the fork is. Everything else is in by then.
    let slow = fake.host.hold_once("/git/repositories/f0f0a1b2");
    view.update(cx, |view, cx| {
        view.select(1, cx);
        view.show_section(DetailSection::Files, cx);
    });
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.local_head(1).cloned()),
        None,
        "not before the fork is known"
    );
    drop(slow);
    settle(cx);
    assert!(
        matches!(
            view.read_with(cx, |view, _| view.local_head(1).cloned()),
            Some(LocalHead::Here { .. })
        ),
        "{:?}",
        view.read_with(cx, |view, _| view.local_head(1).cloned())
    );
    assert_eq!(
        git(&local, &["rev-parse", "refs/bonsai/pull/1/head"]),
        commit
    );
}
