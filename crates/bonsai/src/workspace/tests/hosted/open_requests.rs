//! How many requests opening a pull request or showing Issues sends, and
//! how many of them the host answers with 304 Not Modified when it's read
//! again.

use std::sync::{Arc, Mutex};

use bonsai_git::{Git, Repository};
use bonsai_keychain::{MemoryStore, TokenStore};
use bonsai_providers::{
    BoxFuture, ConditionalClient, HttpClient, Method, Person, RateGate, Request, Response,
};

use gpui_kit::TestAppContext;

use super::{ada, ada_on_gitlab, git, pull, setup};
use crate::{
    accounts::accounts_path,
    commands,
    hosted::{Candidates, HostedEnv, HostedView},
    session::Session,
};

/// One request the host saw: its method, URL, and whether it was answered
/// 304 Not Modified.
#[derive(Clone, Debug)]
pub(super) struct Seen {
    method: Method,
    url: String,
    not_modified: bool,
    /// Whether it was asked for on the main thread, where the host was
    /// told how to tell ([`Host::tell_main_thread`]).
    on_main: bool,
    /// What it sent.
    body: Vec<u8>,
}

impl Seen {
    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn on_main(&self) -> bool {
        self.on_main
    }

    /// Whether what it sent holds `text`.
    pub(super) fn sent(&self, text: &str) -> bool {
        String::from_utf8_lossy(&self.body).contains(text)
    }
}

/// Answers GETs from `routes` (the longest key the URL contains), with an
/// `ETag` of the body, and 304 when the request names that `ETag`.
pub(super) struct Host {
    routes: Mutex<Vec<(&'static str, String)>>,
    /// What a request that isn't a GET is answered with, by the end of
    /// its path; `{}` without one.
    writes: Mutex<Vec<(&'static str, String)>>,
    /// Paths answered with an error the next times they're asked for.
    failing: Mutex<Vec<Failing>>,
    /// Paths whose next answer waits until the test lets it through.
    held: Mutex<Vec<(&'static str, futures::channel::oneshot::Receiver<()>)>>,
    /// `Link` headers answered with, by a part of the URL.
    links: Mutex<Vec<(&'static str, String)>>,
    /// What a GET no route answers is answered with: an empty list, as
    /// the host writes one.
    empty: &'static str,
    /// What the host does about a request that isn't a GET, before it
    /// answers: a host that keeps what it's sent changes its routes here.
    on_write: Mutex<Option<OnWrite>>,
    /// Says whether what is running now is on the main thread.
    on_main: Mutex<Option<Box<dyn Fn() -> bool + Send + Sync>>>,
    seen: Mutex<Vec<Seen>>,
}

/// What a [`Host`] does about a request that isn't a GET, and what it
/// answers it with, and with which status, when that isn't what its
/// routes say.
type OnWrite = Box<dyn Fn(&Host, &Request) -> Option<(u16, String)> + Send + Sync>;

/// An error a path is answered with.
struct Failing {
    path: &'static str,
    /// How many more requests get it.
    times: usize,
    /// The answer's status; 0 is no answer at all, as when offline.
    status: u16,
    headers: Vec<(String, String)>,
    /// What the answer says, when it isn't a plain server error.
    body: Option<String>,
    /// Whether only requests that aren't GETs get it.
    writes_only: bool,
    /// Whether only GETs get it.
    reads_only: bool,
    /// What the request's address must hold besides, such as a page of
    /// its query.
    holding: Option<&'static str>,
}

impl Host {
    pub(super) fn new(routes: Vec<(&'static str, String)>) -> Arc<Self> {
        Self::with_empty(routes, "[]")
    }

    /// A host that writes an empty list as `empty`.
    pub(super) fn with_empty(
        routes: Vec<(&'static str, String)>,
        empty: &'static str,
    ) -> Arc<Self> {
        Arc::new(Self {
            empty,
            on_write: Mutex::new(None),
            on_main: Mutex::new(None),
            routes: Mutex::new(routes),
            writes: Mutex::new(Vec::new()),
            failing: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
            links: Mutex::new(Vec::new()),
            seen: Mutex::new(Vec::new()),
        })
    }

    /// Answers `key` with `body` from now on.
    pub(super) fn set(&self, key: &'static str, body: String) {
        let mut routes = self.routes.lock().unwrap();
        match routes.iter_mut().find(|(route, _)| *route == key) {
            Some(route) => route.1 = body,
            None => routes.push((key, body)),
        }
    }

    /// Has `to` wherever the host's routes and their answers have
    /// `from`: a made-up commit's hash becomes a real one's.
    pub(super) fn rename(&self, from: &str, to: &str) {
        for (key, body) in self.routes.lock().unwrap().iter_mut() {
            if key.contains(from) {
                *key = Box::leak(key.replace(from, to).into_boxed_str());
            }
            *body = body.replace(from, to);
        }
    }

    /// Answers `key` with `body` from now on, ahead of every route there
    /// is: one whose key the same URL also matches no longer answers it.
    pub(super) fn set_first(&self, key: &'static str, body: String) {
        self.routes.lock().unwrap().insert(0, (key, body));
    }

    /// Answers each request that isn't a GET and whose path ends with
    /// `key` with `body` from now on.
    pub(super) fn answer_writes(&self, key: &'static str, body: String) {
        self.writes.lock().unwrap().push((key, body));
    }

    /// Has `on_write` see each request that isn't a GET before it's
    /// answered, so it can change what the host answers from then on,
    /// and answer the request itself.
    pub(super) fn on_write(
        &self,
        on_write: impl Fn(&Host, &Request) -> Option<(u16, String)> + Send + Sync + 'static,
    ) {
        *self.on_write.lock().unwrap() = Some(Box::new(on_write));
    }

    /// Has each request seen from now on say whether it was asked for on
    /// the main thread, as `on_main` tells when it is asked.
    pub(super) fn tell_main_thread(&self, on_main: impl Fn() -> bool + Send + Sync + 'static) {
        *self.on_main.lock().unwrap() = Some(Box::new(on_main));
    }

    /// Answers the next request whose path ends with `path` with an error.
    pub(super) fn fail_once(&self, path: &'static str) {
        self.fail(path, 1, 500, &[]);
    }

    /// Answers the next `times` requests whose path ends with `path`
    /// with `status` and `headers`; a status of 0 is no answer at all, as
    /// when offline.
    pub(super) fn fail(
        &self,
        path: &'static str,
        times: usize,
        status: u16,
        headers: &[(&str, &str)],
    ) {
        self.failing.lock().unwrap().push(Failing {
            path,
            times,
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: None,
            writes_only: false,
            reads_only: false,
            holding: None,
        });
    }

    /// [`Self::fail`] for the requests whose address also holds
    /// `holding`, such as one page of a list.
    pub(super) fn fail_holding(
        &self,
        path: &'static str,
        holding: &'static str,
        times: usize,
        status: u16,
    ) {
        self.fail(path, times, status, &[]);
        if let Some(failing) = self.failing.lock().unwrap().last_mut() {
            failing.holding = Some(holding);
        }
    }

    /// Answers every GET whose path ends with `path` with 404 from
    /// now on while `missing`, and as it's set up to once it isn't.
    pub(super) fn set_missing(&self, path: &'static str, missing: bool) {
        let mut failing = self.failing.lock().unwrap();
        failing.retain(|f| !(f.path == path && f.status == 404 && f.times > usize::MAX / 2));
        if missing {
            failing.push(Failing {
                path,
                times: usize::MAX,
                status: 404,
                headers: Vec::new(),
                body: Some(r#"{"message":"404 Not Found"}"#.to_owned()),
                writes_only: false,
                reads_only: true,
                holding: None,
            });
        }
    }

    /// Refuses the next request that isn't a GET and whose path ends
    /// with `path`, with `status` and `body`, as the host says why.
    pub(super) fn refuse_once(&self, path: &'static str, status: u16, body: &str) {
        self.failing.lock().unwrap().push(Failing {
            path,
            times: 1,
            status,
            headers: Vec::new(),
            body: Some(body.to_owned()),
            writes_only: true,
            reads_only: false,
            holding: None,
        });
    }

    /// Holds back the answer to the next request whose path ends with
    /// `path`, as a slow network would, until what's returned is sent or
    /// dropped.
    pub(super) fn hold_once(&self, path: &'static str) -> futures::channel::oneshot::Sender<()> {
        let (send, receive) = futures::channel::oneshot::channel();
        self.held.lock().unwrap().push((path, receive));
        send
    }

    /// Answers each request whose URL contains `key` with a `Link`
    /// header of `link`, as a list with more pages is.
    pub(super) fn link(&self, key: &'static str, link: String) {
        self.links.lock().unwrap().push((key, link));
    }

    /// Answers as it's set up to again.
    pub(super) fn recover(&self) {
        self.failing.lock().unwrap().clear();
    }

    pub(super) fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl HttpClient for Host {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let path = request.url.split('?').next().unwrap_or_default();
        let failed = {
            let mut failing = self.failing.lock().unwrap();
            let found = failing.iter().position(|f| {
                path.ends_with(f.path)
                    && f.holding.is_none_or(|part| request.url.contains(part))
                    && !(f.writes_only && request.method == Method::Get)
                    && !(f.reads_only && request.method != Method::Get)
            });
            found.map(|i| {
                failing[i].times -= 1;
                let answer = (
                    failing[i].status,
                    failing[i].headers.clone(),
                    failing[i].body.clone(),
                );
                if failing[i].times == 0 {
                    failing.remove(i);
                }
                answer
            })
        };
        // A write the host refuses changes nothing in it.
        let mut answered = None;
        if request.method != Method::Get && failed.is_none() {
            let on_write = self.on_write.lock().unwrap().take();
            if let Some(on_write) = on_write {
                answered = on_write(self, &request);
                *self.on_write.lock().unwrap() = Some(on_write);
            }
        }
        // A key with a `?` or an `=` is matched with the query; any other
        // is the end of the path.
        let written = (request.method != Method::Get)
            .then(|| {
                let writes = self.writes.lock().unwrap();
                writes
                    .iter()
                    .find(|(key, _)| path.ends_with(key))
                    .map(|(_, body)| body.clone())
            })
            .flatten();
        let body = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .filter(|_| written.is_none())
            .find(|(key, _)| {
                if key.contains(['?', '=']) {
                    request.url.contains(key)
                } else {
                    path.ends_with(key)
                }
            })
            .map_or_else(
                || {
                    if request.method == Method::Get {
                        self.empty.to_owned()
                    } else {
                        "{}".to_owned()
                    }
                },
                |(_, body)| body.clone(),
            );
        let status = answered.as_ref().map_or(200, |(status, _)| *status);
        let body = answered.map(|(_, body)| body).or(written).unwrap_or(body);
        let etag = format!("\"{:x}\"", {
            use std::hash::{Hash as _, Hasher as _};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            body.hash(&mut hasher);
            hasher.finish()
        });
        let not_modified = failed.is_none()
            && request.method == Method::Get
            && request.header_value("If-None-Match") == Some(etag.as_str());
        self.seen.lock().unwrap().push(Seen {
            method: request.method,
            url: request.url.clone(),
            not_modified,
            on_main: self.on_main.lock().unwrap().as_ref().is_some_and(|on| on()),
            body: request.body.clone(),
        });
        let response = if let Some((status, headers, body)) = failed {
            if status == 0 {
                return Box::pin(async { Err("Could not resolve host".to_owned()) });
            }
            Response {
                status,
                headers,
                body: body.map_or_else(
                    || br#"{"message":"Server Error"}"#.to_vec(),
                    String::into_bytes,
                ),
            }
        } else {
            let mut headers = vec![("ETag".to_owned(), etag)];
            headers.extend(
                self.links
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| request.url.contains(key))
                    .map(|(_, link)| ("Link".to_owned(), link.clone())),
            );
            Response {
                status: if not_modified { 304 } else { status },
                headers,
                body: if not_modified {
                    Vec::new()
                } else {
                    body.into_bytes()
                },
            }
        };
        let gate = {
            let mut held = self.held.lock().unwrap();
            held.iter()
                .position(|(held, _)| path.ends_with(held))
                .map(|i| held.remove(i).1)
        };
        // Each answer takes a turn to come, as over a network, so what's
        // asked at once is in flight at once.
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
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
/// view once its list is in, with what showing Pull Requests asked for
/// (the repository was open, its branch badges read).
pub(super) fn open_list<'a>(
    cx: &'a mut TestAppContext,
    remote: &str,
    gitlab: bool,
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<HostedView>,
    &'a mut gpui_kit::VisualTestContext,
    tempfile::TempDir,
    Vec<Seen>,
) {
    open_section(cx, remote, gitlab, false, host)
}

/// Opens Pull Requests, or Issues when `issues` is set, on `remote` with
/// `host` answering, and returns the view once its list is in, with what
/// showing it asked for (the repository was open, its branch badges and
/// the commit composer's open issues read).
fn open_section<'a>(
    cx: &'a mut TestAppContext,
    remote: &str,
    gitlab: bool,
    issues: bool,
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<HostedView>,
    &'a mut gpui_kit::VisualTestContext,
    tempfile::TempDir,
    Vec<Seen>,
) {
    let (workspace, cx, dir, _) = open_repository(cx, remote, gitlab, host);
    if issues {
        cx.dispatch_action(commands::ShowIssues);
    } else {
        cx.dispatch_action(commands::ShowPullRequests);
    }
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    (view, cx, dir, host.take())
}

/// Opens a repository cloned from `remote` with `host` answering, as the
/// app sends requests, and waits for what opening it reads: the branch
/// badges' open pull requests and the commit composer's open issues.
pub(super) fn open_repository<'a>(
    cx: &'a mut TestAppContext,
    remote: &str,
    gitlab: bool,
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
    &'a mut gpui_kit::VisualTestContext,
    tempfile::TempDir,
    Vec<Seen>,
) {
    let account = if gitlab { ada_on_gitlab } else { ada };
    let (workspace, cx, dir) = open_repository_as(cx, remote, account, host);
    // The branch badges read the open pull requests as the repository
    // opened.
    let opening = host.take();
    assert_eq!(
        opening
            .iter()
            .filter(|s| s.url.contains("/pulls?") || s.url.contains("/merge_requests?"))
            .count(),
        1,
        "{opening:?}"
    );
    // So did the commit composer the open issues, for Close an Issue.
    assert_eq!(
        opening
            .iter()
            .filter(|s| s.url.contains("/issues?"))
            .count(),
        1,
        "{opening:?}"
    );
    (workspace, cx, dir, opening)
}

/// Opens a repository cloned from `remote`, signed in as `account` adds
/// the account, with `host` answering as the app sends requests, and
/// waits for what opening it reads. What was asked is left with `host`.
pub(super) fn open_repository_as<'a>(
    cx: &'a mut TestAppContext,
    remote: &str,
    account: impl FnOnce(&std::path::Path, &Arc<dyn TokenStore>),
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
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
    // Git reaches a repository beside this one in the remote's place, so
    // a fetch after something done here stays off the network.
    let upstream = root.join("upstream.git");
    std::fs::create_dir(&upstream).unwrap();
    git(&upstream, &["init", "-q", "--bare", "-b", "main"]);
    git(
        &local,
        &[
            "config",
            &format!("url.{}.insteadOf", upstream.display()),
            remote,
        ],
    );
    git(&local, &["push", "-q", "origin", "main"]);
    let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
    account(&root, &store);
    let (workspace, cx) = setup(cx, Session::default(), None);
    // As the app sends them: conditionally, through one cache, behind
    // the gate that holds requests back while the host limits them (by
    // the clock the test moves).
    let clock = cx.executor();
    let client: Arc<dyn HttpClient> = Arc::new(RateGate::with_clock(
        ConditionalClient::new(host.clone()),
        move || clock.now(),
    ));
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
    settle(cx);
    (workspace, cx, dir)
}

/// Runs everything started, drawing the window in between so what the
/// view reads as it renders is read too.
pub(super) fn settle(cx: &mut gpui_kit::VisualTestContext) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
    }
    cx.run_until_parked();
}

/// What was asked, as `GET path` (`POST` for any other method), the host
/// and query left out, sorted, with ` 304` on those answered so.
pub(super) fn asked(seen: &[Seen], api: &str) -> Vec<String> {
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
    let (view, cx, _dir, listing) =
        open_list(cx, "https://github.com/ada/engine.git", false, &host);
    let api = "https://api.github.com/repos/ada/engine";
    // The list opens on #2, on the page the branch badges just read.
    // Thirteen before: the list again (a 304), who can be assigned, the
    // teams and the milestones for menus that aren't open, and the files
    // for the code owners the reviewer menu names.
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(2)
    );
    assert_eq!(
        asked(&listing, api),
        [
            "GET ",
            "GET /commits/abc2/check-runs",
            "GET /commits/abc2/status",
            "GET /issues/2/comments",
            "GET /issues/2/events",
            // The threads on its diff, which the conversation lists.
            "GET /pulls/2/comments",
            "GET /pulls/2/requested_reviewers",
            "GET /pulls/2/reviews",
            "POST https://api.github.com/graphql",
        ]
    );
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    // Eleven at first: the line comments, viewed files and your last
    // review (the reviews a second time) were read for the Files tab,
    // which isn't showing; then eight, with the files for the reviewer
    // menu. The line comments are read again now, once, for the threads
    // the conversation lists: not the viewed files or your last review.
    assert_eq!(
        asked(&host.take(), api),
        [
            "GET /commits/abc1/check-runs",
            "GET /commits/abc1/status",
            "GET /issues/1/comments",
            "GET /issues/1/events",
            "GET /pulls/1/comments",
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
            // The threads the conversation lists.
            "GET /pulls/1/comments 304",
            // The reviews' messages, which show in the conversation.
            "GET /pulls/1/reviews 304",
        ]
    );
    // The reviewer menu reads who it offers as it opens: the people, the
    // teams, and the files for the code owners.
    let menu = view.read_with(cx, |view, _| view.reviewers_menu().clone());
    cx.update(|window, cx| menu.update(cx, |menu, cx| menu.open(window, cx)));
    settle(cx);
    assert_eq!(
        asked(&host.take(), api),
        ["GET /assignees", "GET /pulls/1/files", "GET /teams"]
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.owners_of(view.selected().unwrap())),
        ["linus"]
    );
    // Opened again, it has them; so has the assignees menu.
    cx.update(|window, cx| menu.update(cx, |menu, cx| menu.close(false, window, cx)));
    settle(cx);
    cx.update(|window, cx| menu.update(cx, |menu, cx| menu.open(window, cx)));
    settle(cx);
    assert!(cx.update(|_, cx| menu.read(cx).is_open()));
    view.update(cx, HostedView::load_assignee_choices);
    settle(cx);
    assert_eq!(asked(&host.take(), api), Vec::<String>::new());
    // The milestones are read for their own menu, once.
    view.update(cx, HostedView::load_milestone_choices);
    view.update(cx, HostedView::load_milestone_choices);
    settle(cx);
    assert_eq!(asked(&host.take(), api), ["GET /milestones"]);
    // The Files tab reads what it shows beside the files, which are in.
    // Not the line comments again: they came with the conversation.
    view.update(cx, |view, cx| view.show_files(true, cx));
    settle(cx);
    assert_eq!(
        asked(&host.take(), api),
        [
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
    let (view, cx, _dir, listing) = open_list(cx, "https://gitlab.com/ada/engine.git", true, &host);
    let api = "https://gitlab.com/api/v4/projects/ada%2Fengine";
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(5)
    );
    // Twelve before: the list again (a 304), the members and milestones
    // for menus that aren't open, and the diffs for the code owners. The
    // project itself is read for whether it merges through merge trains.
    assert_eq!(
        asked(&listing, api),
        [
            "GET ",
            "GET /merge_requests/5",
            "GET /merge_requests/5/approvals",
            // The threads on its diff, which the conversation lists.
            "GET /merge_requests/5/discussions",
            "GET /merge_requests/5/notes",
            "GET /merge_requests/5/resource_label_events",
            "GET /merge_requests/5/resource_milestone_events",
            "GET /merge_requests/5/resource_state_events",
            "GET /merge_requests/5/reviewers",
            "GET /repository/commits/abc4/statuses",
        ]
    );
    view.update(cx, |view, cx| view.select(4, cx));
    settle(cx);
    // Eleven at first: the merge request was read twice (for its merge
    // and its branch setting) and the discussions for the Files tab;
    // then nine, with the diffs for the reviewer menu. The discussions
    // are read now, once, for the threads the conversation lists.
    // Both have the same head, so its statuses haven't changed; nor has
    // the project, read for its merge trains.
    assert_eq!(
        asked(&host.take(), api),
        [
            "GET  304",
            "GET /merge_requests/4",
            "GET /merge_requests/4/approvals",
            "GET /merge_requests/4/discussions",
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
    // With the discussions, for the threads the conversation lists.
    assert_eq!(reloaded.len(), 7);
    assert!(reloaded.iter().all(|s| s.not_modified), "{reloaded:?}");
    // The reviewer menu reads the members and the diffs as it opens.
    view.update(cx, HostedView::load_reviewer_choices);
    settle(cx);
    assert_eq!(
        asked(&host.take(), api),
        ["GET /members/all", "GET /merge_requests/4/diffs"]
    );
    view.update(cx, HostedView::load_reviewer_choices);
    settle(cx);
    assert_eq!(asked(&host.take(), api), Vec::<String>::new());
}

/// A pull request on GitHub whose people are `linus`, the list holding
/// #1 alone.
fn one_github_pull() -> Arc<Host> {
    Host::new(vec![
        (
            "/repos/ada/engine/pulls?",
            format!("[{}]", pull(1, "feature", "ada/engine", false)),
        ),
        ("/pulls/1", pull(1, "feature", "ada/engine", false)),
        ("/assignees", r#"[{"login":"linus"}]"#.to_owned()),
        (
            "/repos/ada/engine",
            r#"{"delete_branch_on_merge":false}"#.to_owned(),
        ),
        ("/graphql", r#"{"data":{}}"#.to_owned()),
    ])
}

/// How many times `seen` asks who can be assigned.
fn assignee_reads(seen: &[Seen]) -> usize {
    seen.iter()
        .filter(|s| {
            s.url
                .split('?')
                .next()
                .unwrap_or_default()
                .ends_with("/assignees")
        })
        .count()
}

#[gpui_kit::test]
fn a_menu_whose_people_failed_reads_them_again_as_it_reopens(cx: &mut TestAppContext) {
    let host = one_github_pull();
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    host.fail_once("/assignees");
    let menu = view.read_with(cx, |view, _| view.reviewers_menu().clone());
    cx.update(|window, cx| menu.update(cx, |menu, cx| menu.open(window, cx)));
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 1);
    assert!(matches!(
        view.read_with(cx, |view, _| view.candidates().cloned()),
        Some(Candidates::Failed(_))
    ));
    // Not while it stays open.
    view.update(cx, |_, cx| cx.notify());
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 0);
    // Closed and opened again, it tries again.
    cx.update(|window, cx| menu.update(cx, |menu, cx| menu.close(false, window, cx)));
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 0);
    cx.update(|window, cx| menu.update(cx, |menu, cx| menu.open(window, cx)));
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 1);
    assert_eq!(
        view.read_with(cx, |view, _| view.candidates().cloned()),
        Some(Candidates::Loaded(vec![Person {
            username: "linus".into(),
            display_name: None,
            avatar_url: None,
        }]))
    );
}

#[gpui_kit::test]
fn an_at_in_a_comment_offers_the_people_once_read(cx: &mut TestAppContext) {
    let host = one_github_pull();
    let (view, cx, _dir, _) = open_list(cx, "https://github.com/ada/engine.git", false, &host);
    let comment_box = view
        .read_with(cx, |view, _| view.comment_box().cloned())
        .expect("the comment box is drawn");
    let type_text = |text: &'static str, cx: &mut gpui_kit::VisualTestContext| {
        cx.update(|window, cx| {
            comment_box.update(cx, |state, cx| state.set_value(text, window, cx));
        });
    };
    let offered = |cx: &mut gpui_kit::VisualTestContext| {
        cx.update(|_, cx| {
            comment_box
                .read(cx)
                .highlighted_suggestion()
                .map(|suggestion| suggestion.value.to_string())
        })
    };
    // The first read fails.
    host.fail_once("/assignees");
    type_text("@", cx);
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 1);
    // Typing on after the `@` doesn't ask again.
    type_text("@l", cx);
    settle(cx);
    type_text("@li", cx);
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 0);
    // Another `@` does; typed on while they're read, it offers them as
    // they come.
    type_text("", cx);
    type_text("@", cx);
    type_text("@lin", cx);
    assert_eq!(offered(cx), None);
    settle(cx);
    assert_eq!(assignee_reads(&host.take()), 1);
    assert_eq!(offered(cx).as_deref(), Some("@linus"));
}

/// How many requests for the open issues `seen` holds.
fn issue_lists(seen: &[Seen]) -> usize {
    seen.iter().filter(|s| s.url.contains("/issues?")).count()
}

#[gpui_kit::test]
fn showing_github_issues(cx: &mut TestAppContext) {
    let issue = |number: u64| {
        format!(
            r#"{{"number":{number},"title":"Issue {number}","body":"","user":{{"login":"margaret"}},"state":"open","labels":[],"comments":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","html_url":"https://github.com/ada/engine/issues/{number}"}}"#
        )
    };
    let host = Host::new(vec![
        (
            "/repos/ada/engine/issues?",
            format!("[{},{}]", issue(9), issue(8)),
        ),
        ("/issues/9", issue(9)),
    ]);
    let (view, cx, _dir, listing) =
        open_section(cx, "https://github.com/ada/engine.git", false, true, &host);
    // The list opens on #9, on the page the commit composer read for
    // Close an Issue as the repository opened. Three before: the list
    // again, answered 304.
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(9)
    );
    assert_eq!(
        asked(&listing, "https://api.github.com/repos/ada/engine"),
        ["GET /issues/9/comments", "GET /issues/9/events"]
    );
    // Reload reads it again, and the host says nothing changed.
    view.update(cx, HostedView::reload);
    settle(cx);
    let reloaded = host.take();
    assert_eq!(issue_lists(&reloaded), 1, "{reloaded:?}");
    assert!(
        reloaded
            .iter()
            .filter(|s| s.url.contains("/issues?"))
            .all(|s| s.not_modified),
        "{reloaded:?}"
    );
    // Another filter asks the host.
    view.update(cx, |view, cx| {
        view.set_filter(bonsai_providers::StateFilter::Closed, cx);
    });
    settle(cx);
    assert_eq!(issue_lists(&host.take()), 1);
}

#[gpui_kit::test]
fn showing_gitlab_issues(cx: &mut TestAppContext) {
    let issue = |number: u64| {
        format!(
            r#"{{"iid":{number},"title":"Issue {number}","description":null,"author":{{"username":"grace","name":"Grace","avatar_url":null}},"state":"opened","labels":[],"user_notes_count":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","web_url":"https://gitlab.com/ada/engine/-/issues/{number}"}}"#
        )
    };
    let host = Host::new(vec![
        ("/issues?", format!("[{},{}]", issue(7), issue(6))),
        ("/issues/7", issue(7)),
    ]);
    let (view, cx, _dir, listing) =
        open_section(cx, "https://gitlab.com/ada/engine.git", true, true, &host);
    // Five before: the list again, answered 304.
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_number()),
        Some(7)
    );
    assert_eq!(
        asked(&listing, "https://gitlab.com/api/v4/projects/ada%2Fengine"),
        [
            "GET /issues/7/notes",
            "GET /issues/7/resource_label_events",
            "GET /issues/7/resource_milestone_events",
            "GET /issues/7/resource_state_events",
        ]
    );
}
