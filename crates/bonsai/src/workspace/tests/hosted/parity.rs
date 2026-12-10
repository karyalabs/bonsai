//! The flows that matter most, each run against a fake of every host:
//! opening a pull request and reading its conversation, commenting,
//! approving, merging, its checks, and the CI runs list. The same things
//! must show whichever host answers.

use bonsai_providers::{CheckState, ItemState, ProviderKind, ReviewState, Verdict};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{Fake, api, open_pulls};
use super::open_requests::{Host, asked, settle};
use crate::hosted::{Checks, Conversation, HostedView};

/// Runs `$flow` against a fake of each host, as a test of its own.
macro_rules! on_each_host {
    ($flow:ident) => {
        mod $flow {
            use super::*;

            #[gpui_kit::test]
            fn github(cx: &mut TestAppContext) {
                super::$flow(cx, ProviderKind::GitHub);
            }

            #[gpui_kit::test]
            fn gitlab(cx: &mut TestAppContext) {
                super::$flow(cx, ProviderKind::GitLab);
            }

            #[gpui_kit::test]
            fn bitbucket(cx: &mut TestAppContext) {
                super::$flow(cx, ProviderKind::Bitbucket);
            }

            #[gpui_kit::test]
            fn gitea(cx: &mut TestAppContext) {
                super::$flow(cx, ProviderKind::Gitea);
            }

            #[gpui_kit::test]
            fn azure_devops(cx: &mut TestAppContext) {
                super::$flow(cx, ProviderKind::AzureDevOps);
            }
        }
    };
}

/// What `who` (`Ada` or `Grace`) shows as on `kind`: GitHub's API gives
/// no name but the login.
fn shown_as(kind: ProviderKind, who: &str) -> String {
    if kind == ProviderKind::GitHub {
        who.to_lowercase()
    } else {
        who.to_owned()
    }
}

/// What was asked of `kind`'s host since the last look, once everything
/// started is done.
fn seen(cx: &mut VisualTestContext, kind: ProviderKind, host: &Host) -> Vec<String> {
    settle(cx);
    asked(&host.take(), api(kind))
}

/// The conversation of pull request 1 as it shows: who said what.
fn conversation(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, String)> {
    view.read_with(cx, |view, _| match view.conversation(1) {
        Some(Conversation::Loaded(comments)) => comments
            .iter()
            .map(|c| (c.author.name().to_owned(), c.body.clone()))
            .collect(),
        other => panic!("the conversation isn't in: {other:?}"),
    })
}

/// Nothing failed: neither the list, nor what was last done.
fn assert_no_error(view: &gpui_kit::Entity<HostedView>, cx: &mut VisualTestContext) {
    view.read_with(cx, |view, _| {
        assert_eq!(view.error(), None);
        assert_eq!(view.action_error(1), None);
    });
}

fn opens_a_pull_request_and_reads_its_conversation(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    view.read_with(cx, |view, _| {
        let item = view.selected().expect("the list opens on its first row");
        assert_eq!(item.number, 1);
        assert_eq!(item.title, "Pull 1");
        assert_eq!(item.body, "About **feature**.");
        assert_eq!(item.state, ItemState::Open);
        assert_eq!(item.author.name(), shown_as(kind, "Grace"));
        let pull = item.pull.as_ref().expect("it is a pull request");
        assert_eq!(pull.head, "feature");
        assert_eq!(pull.base, "main");
        assert_eq!(pull.head_sha.as_deref(), Some("abc1"));
        assert_eq!(pull.head_fork, None);
    });
    assert_eq!(
        conversation(&view, cx),
        [(shown_as(kind, "Grace"), "Ready for a look".to_owned())]
    );
    // Someone else comments: Reload shows it, in order.
    fake.change(|world| world.comments.push(("grace", "Any thoughts?".to_owned())));
    fake.host.take();
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(
        conversation(&view, cx),
        [
            (shown_as(kind, "Grace"), "Ready for a look".to_owned()),
            (shown_as(kind, "Grace"), "Any thoughts?".to_owned())
        ]
    );
}
on_each_host!(opens_a_pull_request_and_reads_its_conversation);

fn comments_on_a_pull_request(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
    cx.simulate_input("Looks good to me");
    settle(cx);
    fake.host.take();
    cx.simulate_keystrokes(super::flows::SEND);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    // One request, and the host has the comment.
    assert_eq!(
        sent.iter().filter(|s| s.starts_with("POST ")).count(),
        1,
        "{sent:?}"
    );
    assert_eq!(
        fake.world().comments,
        [
            ("grace", "Ready for a look".to_owned()),
            ("ada", "Looks good to me".to_owned())
        ]
    );
    // It shows under the one before, as Ada's, and the box is empty.
    assert_eq!(
        conversation(&view, cx),
        [
            (shown_as(kind, "Grace"), "Ready for a look".to_owned()),
            (shown_as(kind, "Ada"), "Looks good to me".to_owned())
        ]
    );
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
    // Read again, it is there once.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(conversation(&view, cx).len(), 2);
}
on_each_host!(comments_on_a_pull_request);

/// Who the reviewers' row shows for pull request 1, and where each one's
/// review stands.
fn reviewers(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, ReviewState)> {
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        view.shown_reviewers(&item)
            .into_iter()
            .map(|status| (status.reviewer.name().to_owned(), status.state))
            .collect()
    })
}

fn approves_a_pull_request(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_eq!(reviewers(&view, cx), []);
    fake.host.take();
    view.update_in(cx, |view, window, cx| {
        view.review(Verdict::Approve, window, cx);
    });
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert!(fake.world().approved, "{sent:?}");
    // Nothing else was written: no comment with an empty review.
    assert_eq!(fake.world().comments.len(), 1, "{sent:?}");
    assert_eq!(
        sent.iter().filter(|s| s.starts_with("POST ")).count(),
        1,
        "{sent:?}"
    );
    // The reviewers' row says so without a reload.
    let ada = if kind == ProviderKind::AzureDevOps {
        "ada@fabrikam.com"
    } else {
        "ada"
    };
    assert_eq!(
        reviewers(&view, cx),
        [(ada.to_owned(), ReviewState::Approved)],
        "{sent:?}"
    );
    // And after one.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(
        reviewers(&view, cx),
        [(ada.to_owned(), ReviewState::Approved)]
    );
}
on_each_host!(approves_a_pull_request);

fn approves_with_a_message(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let composer = view.read_with(cx, |view, _| view.composer().cloned().unwrap());
    cx.update(|window, cx| {
        composer.update(cx, |input, cx| input.set_value("Ship it", window, cx));
    });
    settle(cx);
    fake.host.take();
    view.update_in(cx, |view, window, cx| {
        view.review(Verdict::Approve, window, cx);
    });
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let world = fake.world();
    assert!(world.approved, "{sent:?}");
    // The host has the message once: with the review, or as a comment.
    let said: Vec<&str> = world
        .comments
        .iter()
        .skip(1)
        .map(|(_, body)| body.as_str())
        .chain(world.review_message.as_deref())
        .collect();
    assert_eq!(said, ["Ship it"], "{sent:?}");
    // It shows in the conversation without a reload, and the box is
    // empty.
    let shown = [
        (shown_as(kind, "Grace"), "Ready for a look".to_owned()),
        (shown_as(kind, "Ada"), "Ship it".to_owned()),
    ];
    assert_eq!(conversation(&view, cx), shown, "{sent:?}");
    assert_eq!(
        composer.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    assert_eq!(conversation(&view, cx), shown);
}
on_each_host!(approves_with_a_message);

fn merges_a_pull_request(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    fake.host.take();
    view.update(cx, HostedView::merge);
    let sent = seen(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    assert_eq!(fake.world().state, "merged", "{sent:?}");
    assert_eq!(
        sent.iter().filter(|s| s.starts_with("POST ")).count(),
        1,
        "{sent:?}"
    );
    // A merge commit, of the head that showed, keeping the branch (the
    // box wasn't ticked): each host in its own words.
    let merged = fake.world().merged_with.expect("the merge was sent");
    let expected = match kind {
        ProviderKind::GitHub => serde_json::json!({"merge_method": "merge", "sha": "abc1"}),
        ProviderKind::GitLab => serde_json::json!({
            "squash": false, "should_remove_source_branch": false, "sha": "abc1"
        }),
        // Bitbucket takes no head to merge: it's read and compared first.
        ProviderKind::Bitbucket => serde_json::json!({
            "type": "pullrequest", "merge_strategy": "merge_commit", "close_source_branch": false
        }),
        ProviderKind::Gitea => serde_json::json!({
            "Do": "merge", "delete_branch_after_merge": false, "head_commit_id": "abc1"
        }),
        ProviderKind::AzureDevOps => serde_json::json!({
            "status": "completed",
            "lastMergeSourceCommit": {"commitId": "abc1"},
            "completionOptions": {"mergeStrategy": "noFastForward", "deleteSourceBranch": false}
        }),
    };
    assert_eq!(merged, expected);
    // It shows as merged at once, still selected.
    view.read_with(cx, |view, _| {
        let item = view.selected().expect("it stays selected");
        assert_eq!((item.number, item.state), (1, ItemState::Merged));
    });
    // The branch's badge, which lists the open pull requests, lets go of
    // it.
    assert_eq!(
        workspace.read_with(cx, |w, cx| {
            w.tabs[w.active]
                .branch_pull
                .read(cx)
                .badge("feature")
                .map(|badge| badge.number)
        }),
        None,
        "{sent:?}"
    );
    // Read again, it is still the one shown, as merged: the open list
    // the host answers with no longer holds it.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_no_error(&view, cx);
    view.read_with(cx, |view, _| {
        let item = view.selected().expect("it stays selected");
        assert_eq!((item.number, item.state), (1, ItemState::Merged));
        assert_eq!(view.shown().len(), 1);
    });
}
on_each_host!(merges_a_pull_request);

fn a_merge_the_host_refuses_says_why(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    // Each host says no in its own way, as its API documents.
    let (path, status, body, why) = match kind {
        ProviderKind::GitHub => (
            "/pulls/1/merge",
            405,
            r#"{"message":"Pull Request is not mergeable","documentation_url":"https://docs.github.com/rest/pulls/pulls#merge-a-pull-request","status":"405"}"#,
            "Pull Request is not mergeable",
        ),
        ProviderKind::GitLab => (
            "/merge_requests/1/merge",
            406,
            r#"{"message":"406 Branch cannot be merged"}"#,
            "Branch cannot be merged",
        ),
        ProviderKind::Bitbucket => (
            "/pullrequests/1/merge",
            400,
            r#"{"type":"error","error":{"message":"You can't merge until you resolve all merge conflicts."}}"#,
            "You can't merge until you resolve all merge conflicts.",
        ),
        ProviderKind::Gitea => (
            "/pulls/1/merge",
            405,
            r#"{"message":"Please try again later","url":"https://codeberg.org/api/swagger"}"#,
            "Please try again later",
        ),
        ProviderKind::AzureDevOps => (
            "/pullRequests/1",
            409,
            r#"{"$id":"1","innerException":null,"message":"TF401027: You need the Git 'PullRequestContribute' permission to perform this action.","typeName":"Microsoft.TeamFoundation.Git.Server.GitNeedsPermissionException, Microsoft.TeamFoundation.Git.Server","typeKey":"GitNeedsPermissionException","errorCode":0,"eventId":3000}"#,
            "You need the Git 'PullRequestContribute' permission",
        ),
    };
    fake.host.refuse_once(path, status, body);
    fake.host.take();
    view.update(cx, HostedView::merge);
    let sent = seen(cx, kind, &fake.host);
    assert_eq!(fake.world().state, "open", "{sent:?}");
    view.read_with(cx, |view, _| {
        // It stays open, with the host's own reason over the merge box.
        let item = view.selected().expect("it stays selected");
        assert_eq!((item.number, item.state), (1, ItemState::Open));
        let error = view.action_error(1).expect("the refusal shows");
        assert!(error.contains(why), "{error:?} {sent:?}");
        // In words alone: no status code, nor the API's own JSON.
        assert!(
            !error.contains("HTTP") && !error.contains('{') && !error.starts_with(char::is_numeric),
            "{error:?}"
        );
        assert_eq!(view.error(), None);
    });
    // The branch keeps its badge.
    assert_eq!(
        workspace.read_with(cx, |w, cx| {
            w.tabs[w.active]
                .branch_pull
                .read(cx)
                .badge("feature")
                .map(|badge| badge.number)
        }),
        Some(1)
    );
    // Asked again, it merges, and the reason goes.
    fake.host.take();
    view.update(cx, HostedView::merge);
    let sent = seen(cx, kind, &fake.host);
    assert_eq!(fake.world().state, "merged", "{sent:?}");
    assert_no_error(&view, cx);
}
on_each_host!(a_merge_the_host_refuses_says_why);

/// Pull request 1's checks as they show: each one's name and state.
fn checks(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, CheckState)> {
    view.read_with(cx, |view, _| match view.checks(1) {
        Some(Checks::Loaded(checks)) => checks
            .iter()
            .map(|check| (check.name.clone(), check.state))
            .collect::<Vec<_>>(),
        other => panic!("the checks aren't in: {other:?}"),
    })
}

fn shows_a_pull_requests_checks(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    fake.change(|world| world.lint = "pending");
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_no_error(&view, cx);
    let core = ("core".to_owned(), CheckState::Success);
    assert_eq!(
        checks(&view, cx),
        [core.clone(), ("lint".to_owned(), CheckState::Pending)]
    );
    // One is still going, so they're read again by themselves: it
    // failing shows without a reload.
    fake.change(|world| world.lint = "failure");
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    let polled = seen(cx, kind, &fake.host);
    assert_eq!(
        checks(&view, cx),
        [core.clone(), ("lint".to_owned(), CheckState::Failure)],
        "{polled:?}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.checks_stale(1).map(str::to_owned)),
        None
    );
    // All done: nothing more is asked.
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(120));
    let polled: Vec<String> = seen(cx, kind, &fake.host)
        .into_iter()
        .filter(|asked| {
            ["check-runs", "/status", "/builds"]
                .iter()
                .any(|part| asked.contains(part))
        })
        .collect();
    assert_eq!(polled, Vec::<String>::new());
}
on_each_host!(shows_a_pull_requests_checks);

fn lists_ci_runs_and_a_runs_jobs(cx: &mut TestAppContext, kind: ProviderKind) {
    let fake = Fake::new(kind);
    let (workspace, _view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    fake.host.take();
    cx.dispatch_action(crate::commands::ShowRuns);
    let asked = seen(cx, kind, &fake.host);
    let view = workspace
        .read_with(cx, |w, _| w.runs_view())
        .expect("CI Runs shows");
    let jobs = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.jobs().map(|jobs| {
                jobs.iter()
                    .map(|job| (job.name.clone(), job.state))
                    .collect::<Vec<_>>()
            })
        })
    };
    view.read_with(cx, |view, _| {
        assert_eq!(view.stale(), None, "{asked:?}");
        // Newest first, each with its branch, commit and how it ended.
        assert_eq!(
            view.runs()
                .iter()
                .map(|run| (run.id, run.branch.as_str(), run.sha.as_str(), run.state))
                .collect::<Vec<_>>(),
            [
                (42, "feature", "abc1", CheckState::Failure),
                (41, "main", "abc0", CheckState::Success)
            ],
            "{asked:?}"
        );
        assert_eq!(view.selected().map(|run| run.id), Some(42));
    });
    // The first run's jobs, in the order they ran.
    assert_eq!(
        jobs(cx),
        Some(vec![
            ("core".to_owned(), CheckState::Success),
            ("lint".to_owned(), CheckState::Failure)
        ]),
        "{asked:?}"
    );
    // Another run shows its own.
    view.update(cx, |view, cx| view.select(41, cx));
    let asked = seen(cx, kind, &fake.host);
    assert_eq!(
        jobs(cx),
        Some(vec![("core".to_owned(), CheckState::Success)]),
        "{asked:?}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.stale().map(str::to_owned)),
        None
    );
    // The failed job's log opened with the first run, and says why.
    view.update(cx, |view, cx| view.select(42, cx));
    let asked = seen(cx, kind, &fake.host);
    let log = view.read_with(cx, |view, cx| {
        view.open_log()
            .and_then(|(_, viewer)| viewer.map(|viewer| viewer.read(cx).log().full_text()))
    });
    assert!(
        log.as_deref()
            .is_some_and(|log| log.contains("lint failed")),
        "{log:?} {asked:?}"
    );
}
on_each_host!(lists_ci_runs_and_a_runs_jobs);
