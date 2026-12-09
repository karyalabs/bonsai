//! How many requests opening a pull request sends, and how many of them
//! the host answers with 304 Not Modified when it's read again.

use std::sync::{Arc, Mutex};

use bonsai_git::{Git, Repository};
use bonsai_keychain::{MemoryStore, TokenStore};
use bonsai_providers::{BoxFuture, ConditionalClient, HttpClient, Method, Request, Response};

use gpui_kit::TestAppContext;

use super::{ada, ada_on_gitlab, git, pull, setup};
use crate::{
    accounts::accounts_path,
    commands,
    hosted::{HostedEnv, HostedView},
    session::Session,
};

/// One request the host saw: its method, URL, and whether it was answered
/// 304 Not Modified.
#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    url: String,
    not_modified: bool,
}

/// Answers GETs from `routes` (the longest key the URL contains), with an
/// `ETag` of the body, and 304 when the request names that `ETag`.
struct Host {
    routes: Vec<(&'static str, String)>,
    seen: Mutex<Vec<Seen>>,
}

impl Host {
    fn new(routes: Vec<(&'static str, String)>) -> Arc<Self> {
        Arc::new(Self {
            routes,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl HttpClient for Host {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let path = request.url.split('?').next().unwrap_or_default();
        // A key ending in `?` is a list, matched with its query; any other
        // is the end of the path.
        let body = self
            .routes
            .iter()
            .find(|(key, _)| {
                if key.ends_with('?') {
                    request.url.contains(key)
                } else {
                    path.ends_with(key)
                }
            })
            .map_or_else(
                || {
                    if request.method == Method::Get {
                        "[]".to_owned()
                    } else {
                        "{}".to_owned()
                    }
                },
                |(_, body)| body.clone(),
            );
        let etag = format!("\"{:x}\"", {
            use std::hash::{Hash as _, Hasher as _};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            body.hash(&mut hasher);
            hasher.finish()
        });
        let not_modified = request.method == Method::Get
            && request.header_value("If-None-Match") == Some(etag.as_str());
        self.seen.lock().unwrap().push(Seen {
            method: request.method,
            url: request.url.clone(),
            not_modified,
        });
        let response = Response {
            status: if not_modified { 304 } else { 200 },
            headers: vec![("ETag".to_owned(), etag)],
            body: if not_modified {
                Vec::new()
            } else {
                body.into_bytes()
            },
        };
        // Each answer takes a turn to come, as over a network, so what's
        // asked at once is in flight at once.
        Box::pin(async move {
            let mut waited = false;
            futures::future::poll_fn(|cx| {
                if waited {
                    std::task::Poll::Ready(())
                } else {
                    waited = true;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
            Ok(response)
        })
    }
}

/// Opens Pull Requests on `remote` with `host` answering, and returns the
/// view once its list is in.
fn open_list<'a>(
    cx: &'a mut TestAppContext,
    remote: &str,
    gitlab: bool,
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<HostedView>,
    &'a mut gpui_kit::VisualTestContext,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let local = root.join("engine");
    Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
    // Code owners have the changed files read with the conversation.
    std::fs::write(local.join("CODEOWNERS"), "* @linus\n").unwrap();
    git(&local, &["add", "--all"]);
    git(&local, &["commit", "-q", "-m", "Start"]);
    git(&local, &["remote", "add", "origin", remote]);
    let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
    if gitlab {
        ada_on_gitlab(&root, &store);
    } else {
        ada(&root, &store);
    }
    let (workspace, cx) = setup(cx, Session::default(), None);
    // As the app sends them: conditionally, through one cache.
    let client: Arc<dyn HttpClient> = Arc::new(ConditionalClient::new(host.clone()));
    workspace.update(cx, |workspace, cx| {
        workspace.set_hosted_env(
            HostedEnv {
                accounts_path: accounts_path(&root),
                store,
                client,
            },
            cx,
        );
        workspace.open_path(&local, true, cx).unwrap();
    });
    cx.run_until_parked();
    cx.dispatch_action(commands::ShowPullRequests);
    cx.run_until_parked();
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    (view, cx, dir)
}

/// Runs everything started, drawing the window in between so what the
/// view reads as it renders is read too.
fn settle(cx: &mut gpui_kit::VisualTestContext) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
    }
    cx.run_until_parked();
}

/// What was asked, as `GET path` (`POST` for any other method), the host
/// and query left out, sorted, with ` 304` on those answered so.
fn asked(seen: &[Seen], api: &str) -> Vec<String> {
    let mut asked: Vec<String> = seen
        .iter()
        .map(|s| {
            let path = s.url.trim_start_matches(api);
            let path = path.split('?').next().unwrap_or_default();
            let method = if s.method == Method::Get {
                "GET"
            } else {
                "POST"
            };
            let status = if s.not_modified { " 304" } else { "" };
            format!("{method} {path}{status}")
        })
        .collect();
    asked.sort();
    asked
}

#[gpui_kit::test]
fn opening_a_github_pull_request(cx: &mut TestAppContext) {
    let host = Host::new(vec![
        (
            "/repos/ada/engine/pulls?",
            format!(
                "[{},{}]",
                pull(2, "other", "ada/engine", false),
                pull(1, "feature", "ada/engine", false)
            ),
        ),
        ("/pulls/1", pull(1, "feature", "ada/engine", false)),
        (
            "/pulls/1/requested_reviewers",
            r#"{"users":[{"login":"linus"}],"teams":[]}"#.to_owned(),
        ),
        (
            "/pulls/1/reviews",
            r#"[{"id":8,"user":{"login":"ada"},"state":"COMMENTED","commit_id":"abc0","submitted_at":"2026-11-11T09:00:00Z"}]"#
                .to_owned(),
        ),
        (
            "/pulls/1/files",
            r#"[{"filename":"src/a.rs","status":"modified","additions":1,"deletions":1,"patch":"@@ -1 +1 @@\n-a\n+b"}]"#
                .to_owned(),
        ),
        (
            "/check-runs",
            r#"{"total_count":0,"check_runs":[]}"#.to_owned(),
        ),
        ("/repos/ada/engine", r#"{"delete_branch_on_merge":false}"#.to_owned()),
        ("/graphql", r#"{"data":{}}"#.to_owned()),
    ]);
    let (view, cx, _dir) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    // The list opens on #2, and with it what the repository's menus offer.
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(2)
    );
    host.take();
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    let api = "https://api.github.com/repos/ada/engine";
    // Eleven before: the line comments, viewed files and your last review
    // (the reviews a second time) were read for the Files tab, which
    // isn't showing.
    assert_eq!(
        asked(&host.take(), api),
        [
            "GET /commits/abc1/check-runs",
            "GET /commits/abc1/status",
            "GET /issues/1/comments",
            "GET /issues/1/events",
            "GET /pulls/1/files",
            "GET /pulls/1/requested_reviewers",
            "GET /pulls/1/reviews",
            "POST https://api.github.com/graphql",
        ]
    );
    // Reload reads them again, and the host says nothing changed.
    view.update(cx, HostedView::reload);
    settle(cx);
    assert_eq!(
        asked(&host.take(), api),
        [
            "GET /commits/abc1/check-runs 304",
            "GET /commits/abc1/status 304",
            "GET /issues/1/comments 304",
            "GET /issues/1/events 304",
            "GET /pulls 304",
            "GET /pulls/1/files 304",
        ]
    );
    // The Files tab reads what it shows beside the files, which are in.
    view.update(cx, |view, cx| view.show_files(true, cx));
    settle(cx);
    assert_eq!(
        asked(&host.take(), api),
        [
            "GET /pulls/1/comments",
            "GET /pulls/1/reviews 304",
            "POST https://api.github.com/graphql",
        ]
    );
    // Shown again, nothing is read.
    view.update(cx, |view, cx| view.show_files(false, cx));
    view.update(cx, |view, cx| view.show_files(true, cx));
    settle(cx);
    assert_eq!(asked(&host.take(), api), Vec::<String>::new());
}

#[gpui_kit::test]
fn opening_a_gitlab_merge_request(cx: &mut TestAppContext) {
    let merge_request = r#"{"iid":4,"title":"Crash on start","description":null,"author":{"username":"grace","name":"Grace","avatar_url":null},
   "state":"opened","draft":false,"source_branch":"b","target_branch":"main","source_project_id":1,"target_project_id":1,"sha":"abc4","detailed_merge_status":"not_approved",
   "labels":[],"user_notes_count":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z",
   "web_url":"https://gitlab.com/ada/engine/-/merge_requests/4"}"#;
    let host = Host::new(vec![
        (
            "/merge_requests?",
            format!(
                "[{},{merge_request}]",
                merge_request.replace("\"iid\":4", "\"iid\":5")
            ),
        ),
        ("/merge_requests/4", merge_request.to_owned()),
        (
            "/merge_requests/4/approvals",
            r#"{"approvals_required":1,"approvals_left":1,"approved_by":[]}"#.to_owned(),
        ),
        (
            "/merge_requests/4/diffs",
            r#"[{"old_path":"src/a.rs","new_path":"src/a.rs","new_file":false,"deleted_file":false,"renamed_file":false,"diff":"@@ -1 +1 @@\n-a\n+b\n"}]"#
                .to_owned(),
        ),
    ]);
    let (view, cx, _dir) = open_list(cx, "https://gitlab.com/ada/engine.git", true, &host);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(5)
    );
    host.take();
    view.update(cx, |view, cx| view.select(4, cx));
    settle(cx);
    let api = "https://gitlab.com/api/v4/projects/ada%2Fengine";
    // Eleven before: the merge request was read twice (for its merge
    // and its branch setting) and the discussions for the Files tab.
    // Both have the same head, so its statuses haven't changed.
    assert_eq!(
        asked(&host.take(), api),
        [
            "GET /merge_requests/4",
            "GET /merge_requests/4/approvals",
            "GET /merge_requests/4/diffs",
            "GET /merge_requests/4/notes",
            "GET /merge_requests/4/resource_label_events",
            "GET /merge_requests/4/resource_milestone_events",
            "GET /merge_requests/4/resource_state_events",
            "GET /merge_requests/4/reviewers",
            "GET /repository/commits/abc4/statuses 304",
        ]
    );
    view.update(cx, HostedView::reload);
    settle(cx);
    let reloaded = host.take();
    assert_eq!(reloaded.len(), 7);
    assert!(reloaded.iter().all(|s| s.not_modified), "{reloaded:?}");
}
