//! A fake of each host Bonsai reads: GitHub, GitLab, Bitbucket, Gitea and
//! Azure DevOps, each answering as its API does, for the same repository
//! with the same pull request, so one flow can run against all five.

use std::sync::{Arc, Mutex};

use bonsai_keychain::{Secret, TokenStore};
use bonsai_providers::{Account, ProviderKind, Request};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::open_requests::{Host, open_repository_as, settle};
use crate::{
    accounts::{Accounts, Connected, SignInMethod, accounts_path},
    commands,
    hosted::HostedView,
};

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
pub(super) use on_each_host;

/// The remote a repository on `kind` is cloned from.
pub(super) fn remote(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::GitHub => "https://github.com/ada/engine.git",
        ProviderKind::GitLab => "https://gitlab.com/ada/engine.git",
        ProviderKind::Bitbucket => "https://bitbucket.org/ada/engine.git",
        ProviderKind::Gitea => "https://codeberg.org/ada/engine.git",
        ProviderKind::AzureDevOps => "https://dev.azure.com/fabrikam/Fiber/_git/engine",
    }
}

/// Where `kind`'s API for that repository is, which [`asked`] leaves out.
///
/// [`asked`]: super::open_requests::asked
pub(super) fn api(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::GitHub => "https://api.github.com/repos/ada/engine",
        ProviderKind::GitLab => "https://gitlab.com/api/v4/projects/ada%2Fengine",
        ProviderKind::Bitbucket => "https://api.bitbucket.org/2.0/repositories/ada/engine",
        ProviderKind::Gitea => "https://codeberg.org/api/v1/repos/ada/engine",
        ProviderKind::AzureDevOps => "https://dev.azure.com/fabrikam/Fiber/_apis",
    }
}

/// Signs `ada` in to `kind`.
pub(super) fn sign_in(kind: ProviderKind, root: &std::path::Path, store: &Arc<dyn TokenStore>) {
    let (host, api_url, username) = match kind {
        ProviderKind::GitHub => ("github.com", "https://api.github.com", "ada"),
        ProviderKind::GitLab => ("gitlab.com", "https://gitlab.com/api/v4", "ada"),
        ProviderKind::Bitbucket => ("bitbucket.org", "https://api.bitbucket.org/2.0", "ada"),
        ProviderKind::Gitea => ("codeberg.org", "https://codeberg.org/api/v1", "ada"),
        ProviderKind::AzureDevOps => (
            "dev.azure.com",
            "https://dev.azure.com/fabrikam",
            "ada@fabrikam.com",
        ),
    };
    let mut accounts = Accounts::load(accounts_path(root), store.clone());
    accounts
        .add(
            Connected {
                account: Account {
                    kind,
                    host: host.into(),
                    api_url: api_url.into(),
                    username: username.into(),
                    display_name: None,
                    avatar_url: None,
                },
                method: SignInMethod::Token,
            },
            &Secret::new("t"),
        )
        .unwrap();
}

/// A host of `kind` with nothing in it.
pub(super) fn empty(kind: ProviderKind) -> Arc<Host> {
    Host::with_empty(
        Vec::new(),
        match kind {
            ProviderKind::Bitbucket => r#"{"values":[]}"#,
            ProviderKind::AzureDevOps => r#"{"value":[],"count":0}"#,
            _ => "[]",
        },
    )
}

/// Opens a repository on `kind` with `host` answering, and shows Pull
/// Requests.
pub(super) fn open_pulls<'a>(
    cx: &'a mut TestAppContext,
    kind: ProviderKind,
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
    gpui_kit::Entity<HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (workspace, cx, dir) = open_repository_as(
        cx,
        remote(kind),
        |root, store| sign_in(kind, root, store),
        host,
    );
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace
        .read_with(cx, |w, _| w.hosted_view())
        .unwrap_or_else(|| panic!("{kind:?}: Pull Requests shows"));
    (workspace, view, cx, dir)
}

/// Opens a repository on `kind` with `host` answering, and shows Issues.
pub(super) fn open_issues<'a>(
    cx: &'a mut TestAppContext,
    kind: ProviderKind,
    host: &Arc<Host>,
) -> (
    gpui_kit::Entity<crate::workspace::Workspace>,
    gpui_kit::Entity<HostedView>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (workspace, cx, dir) = open_repository_as(
        cx,
        remote(kind),
        |root, store| sign_in(kind, root, store),
        host,
    );
    cx.dispatch_action(commands::ShowIssues);
    settle(cx);
    let view = workspace
        .read_with(cx, |w, _| w.hosted_view())
        .unwrap_or_else(|| panic!("{kind:?}: Issues shows"));
    (workspace, view, cx, dir)
}

/// Pull request 1 as `kind` writes it: Grace's `feature` into `main`, at
/// `abc1`, in `state` (`open`, `closed` or `merged`).
pub(super) fn pull(kind: ProviderKind, state: &str) -> String {
    match kind {
        ProviderKind::GitHub => {
            let (state, merged) = match state {
                "merged" => ("closed", r#""2026-11-12T10:00:00Z""#),
                state => (state, "null"),
            };
            format!(
                r#"{{"number":1,"title":"Pull 1","body":"About **feature**.","user":{{"login":"grace"}},"state":"{state}","draft":false,"merged_at":{merged},"head":{{"ref":"feature","sha":"abc1","repo":{{"full_name":"ada/engine"}}}},"base":{{"ref":"main","repo":{{"full_name":"ada/engine"}}}},"labels":[],"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/pull/1"}}"#
            )
        }
        ProviderKind::GitLab => {
            let state = if state == "open" { "opened" } else { state };
            format!(
                r#"{{"iid":1,"title":"Pull 1","description":"About **feature**.","author":{{"username":"grace","name":"Grace","avatar_url":null}},"state":"{state}","draft":false,"source_branch":"feature","target_branch":"main","source_project_id":1,"target_project_id":1,"sha":"abc1","diff_refs":{{"base_sha":"base0","head_sha":"abc1","start_sha":"base0"}},"detailed_merge_status":"mergeable","labels":[],"user_notes_count":1,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","web_url":"https://gitlab.com/ada/engine/-/merge_requests/1"}}"#
            )
        }
        ProviderKind::Bitbucket => {
            let state = match state {
                "open" => "OPEN",
                "merged" => "MERGED",
                _ => "DECLINED",
            };
            format!(
                r#"{{"id":1,"title":"Pull 1","description":"About **feature**.","author":{{"display_name":"Grace","nickname":"grace","uuid":"{{g-2}}"}},"state":"{state}","source":{{"branch":{{"name":"feature"}},"commit":{{"hash":"abc1"}},"repository":{{"full_name":"ada/engine"}}}},"destination":{{"branch":{{"name":"main"}},"repository":{{"full_name":"ada/engine"}}}},"reviewers":[],"participants":[],"comment_count":1,"close_source_branch":false,"created_on":"2026-11-10T09:00:00.000000+00:00","updated_on":"2026-11-12T09:00:00.000000+00:00","links":{{"html":{{"href":"https://bitbucket.org/ada/engine/pull-requests/1"}}}}}}"#
            )
        }
        ProviderKind::Gitea => {
            let (state, merged) = match state {
                "merged" => ("closed", true),
                state => (state, false),
            };
            format!(
                r#"{{"number":1,"title":"Pull 1","body":"About **feature**.","user":{{"id":2,"login":"grace","full_name":"Grace","avatar_url":null}},"state":"{state}","merged":{merged},"mergeable":true,"head":{{"ref":"feature","sha":"abc1","repo":{{"full_name":"ada/engine"}}}},"base":{{"ref":"main","repo":{{"full_name":"ada/engine"}}}},"labels":[],"comments":1,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://codeberg.org/ada/engine/pulls/1"}}"#
            )
        }
        ProviderKind::AzureDevOps => {
            let state = match state {
                "open" => "active",
                "merged" => "completed",
                _ => "abandoned",
            };
            format!(
                r#"{{"repository":{{"id":"3411ebc1","name":"engine","project":{{"id":"a7573007","name":"Fiber"}}}},"pullRequestId":1,"codeReviewId":1,"status":"{state}","isDraft":false,"createdBy":{{"id":"19d9411e","displayName":"Grace","uniqueName":"grace@fabrikam.com"}},"creationDate":"2026-11-10T09:00:00Z","title":"Pull 1","description":"About **feature**.","sourceRefName":"refs/heads/feature","targetRefName":"refs/heads/main","mergeStatus":"succeeded","lastMergeSourceCommit":{{"commitId":"abc1"}},"reviewers":[],"labels":[],"url":"https://dev.azure.com/fabrikam/_apis/git/repositories/3411ebc1/pullRequests/1","supportsIterations":true}}"#
            )
        }
    }
}

/// A list holding `items` as `kind` writes one.
pub(super) fn list(kind: ProviderKind, items: &[String]) -> String {
    let items = items.join(",");
    match kind {
        ProviderKind::Bitbucket => format!(r#"{{"values":[{items}]}}"#),
        ProviderKind::AzureDevOps => format!(r#"{{"value":[{items}],"count":1}}"#),
        _ => format!("[{items}]"),
    }
}

/// The id of the repository's label `name`, on the hosts that set labels
/// by id.
fn label_id(name: &str) -> u64 {
    if name == "bug" { 7 } else { 8 }
}

/// How many review threads GitHub's fake answers with at once, as
/// GitHub does at most.
const THREADS_A_PAGE: usize = 100;

/// The name of the GitLab discussion that thread `id` is.
fn discussion(id: u64) -> String {
    format!("6a9c1750b37d513a43987b574953fceb{id:08x}")
}

/// The id of the Gitea review that holds thread `id`'s comments.
fn review_of(id: u64) -> u64 {
    id + 1000
}

/// The id of `who` (`ada` or `grace`), on the hosts that assign by id.
fn user_id(who: &str) -> u64 {
    if who == "ada" { 1 } else { 2 }
}

/// A base branch's merge queue, as the pull request stands in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Queue {
    /// The base branch has none.
    None,
    /// It has one, and the pull request isn't in it.
    Empty,
    /// The pull request is in it, at this place.
    At(u32),
    /// Not in it yet: set to join once its checks pass (GitLab: to
    /// board the merge train when its pipeline succeeds).
    Boarding,
}

/// The file pull request 1 changes, and its diff: line 2 of three goes
/// from `two` to `2`. Its rows, counted from the `@@`, are an unchanged
/// line (1), the removed line (2), the added line (3) and another
/// unchanged one (4).
pub(super) const FILE: &str = "src/a.rs";
pub(super) const PATCH: &str = "@@ -1,3 +1,3 @@\n one\n-two\n+2\n three";
/// [`FILE`] before the pull request and with it, whole, as Azure DevOps
/// gives a file: by its blob.
const OLD_BLOB: (&str, &str) = ("5f3b8a10", "one\ntwo\nthree\n");
const NEW_BLOB: (&str, &str) = ("e21e56d1", "one\n2\nthree\n");
/// The row that is the unchanged line after the change, line 3 of both
/// files.
pub(super) const LAST_ROW: usize = 4;
/// The row of [`FILE`]'s diff that is the line added, line 2 of the new
/// file.
pub(super) const ADDED_ROW: usize = 3;
/// The row that is the line removed, line 2 of the old file.
pub(super) const REMOVED_ROW: usize = 2;

/// A thread of comments on one line of pull request 1's diff, as every
/// host has them in its own shape: GitHub's review thread, GitLab's
/// discussion, Bitbucket's inline comment and its replies, the comments
/// of one Gitea review on one line, Azure DevOps's thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LineThread {
    /// Its first comment's id, which Azure DevOps's thread goes by too.
    pub(super) id: u64,
    pub(super) path: String,
    /// The line in the new file, for an added or unchanged line.
    pub(super) new_line: Option<u32>,
    /// The line in the old file, for a removed line.
    pub(super) old_line: Option<u32>,
    /// The first line of a comment on several lines, which end at the
    /// line above: in the new file, or (a removed line) in the old one.
    pub(super) new_start: Option<u32>,
    pub(super) old_start: Option<u32>,
    pub(super) resolved: bool,
    /// Each comment's id, author (`grace` or `ada`) and words, oldest
    /// first.
    pub(super) comments: Vec<(u64, &'static str, String)>,
}

impl LineThread {
    /// Who said what, oldest first.
    pub(super) fn said(&self) -> Vec<(&'static str, &str)> {
        self.comments
            .iter()
            .map(|(_, who, body)| (*who, body.as_str()))
            .collect()
    }
}

/// A route's key kept for as long as the tests run: a host's routes are
/// named by `&'static str`, and a thread's are made as it is.
fn key(route: String) -> &'static str {
    static KEYS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut keys = KEYS.lock().unwrap();
    if let Some(known) = keys.iter().find(|known| **known == route) {
        return known;
    }
    let kept: &'static str = Box::leak(route.into_boxed_str());
    keys.push(kept);
    kept
}

/// What a fake host holds: pull request 1, its conversation, who
/// approved it and its checks. What's written to the host changes it, and
/// the host answers from it from then on, as a real one would.
// Each flag is one thing a host holds about the pull request.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug)]
pub(super) struct World {
    pub(super) kind: ProviderKind,
    /// `open`, `closed` or `merged`.
    pub(super) state: &'static str,
    /// Its title.
    pub(super) title: String,
    /// Its labels, of the repository's `bug` and `docs`, on the hosts
    /// with labels.
    pub(super) labels: Vec<String>,
    /// Who it is assigned to, by username, on the hosts that assign.
    pub(super) assignees: Vec<String>,
    /// Each comment's author (`grace` or `ada`) and words, oldest first.
    pub(super) comments: Vec<(&'static str, String)>,
    /// Issue 2, Grace's, on the hosts whose issues the flows cover
    /// (GitHub, GitLab and Gitea): `open` or `closed`.
    pub(super) issue_state: &'static str,
    /// Its comments, as the pull request's.
    pub(super) issue_comments: Vec<(&'static str, String)>,
    /// Whether Ada approved it.
    pub(super) approved: bool,
    /// Whether Ada asked for changes to it.
    pub(super) changes_requested: bool,
    /// What Ada said as she approved, on the hosts that keep a review's
    /// message with the review (GitHub and Gitea) and not as a comment.
    pub(super) review_message: Option<String>,
    /// What merging it sent, once it's merged.
    pub(super) merged_with: Option<serde_json::Value>,
    /// Where its `lint` check stands: `failure`, `pending` or `success`.
    /// Its `core` check passed.
    pub(super) lint: &'static str,
    /// The branch it comes from.
    pub(super) head: &'static str,
    /// Whether that branch is in Grace's fork, `grace/engine`, and not
    /// in the repository itself, and then whether the fork lets
    /// maintainers push to it. Every fake's pull request says it is from
    /// a fork; GitHub's answers the rest about one, and Azure DevOps's
    /// says where the fork is while this is `Some(true)`: with
    /// `Some(false)` its fork can't be read.
    pub(super) fork: Option<bool>,
    /// Whether the fork is gone since: deleted, with the pull request
    /// still open. The host then names no repository for its branch.
    /// Azure DevOps has no such pull request to show.
    pub(super) fork_gone: bool,
    /// The base branch's merge queue, when it has one, and where the
    /// pull request is in it while it is. GitHub's fake has one, and
    /// GitLab's, as its project's merge trains.
    pub(super) queue: Queue,
    /// What GitHub's queue says it is doing with the pull request
    /// (`AWAITING_CHECKS`, say), and in how many seconds it reckons to
    /// merge it.
    pub(super) queue_entry: Option<(&'static str, Option<u64>)>,
    /// What was sent to change the queue: the GraphQL mutations GitHub's
    /// fake was sent, by name, and on GitLab's `board` and `leave`.
    pub(super) mutations: Vec<&'static str>,
    /// Whether the repository deletes branches once they're merged.
    pub(super) deletes_merged_branches: bool,
    /// Its description.
    pub(super) description: String,
    /// Whether the base branch holds a merge back until every thread on
    /// the diff is resolved, on GitHub's fake.
    pub(super) requires_resolved_threads: bool,
    /// The threads on lines of its diff, oldest first.
    pub(super) threads: Vec<LineThread>,
    /// The id the next line comment gets.
    next_id: u64,
}

/// What a write to a fake host asks for.
enum Write {
    /// Onto GitLab's merge train: now, or `later`, once its pipeline
    /// passes.
    Board {
        later: bool,
    },
    /// Off it.
    Leave,
    Comment(String),
    /// With the review's message, where the host takes one with it.
    Approve(String),
    /// With the review's message, where the host takes one with it.
    RequestChanges(String),
    Merge,
    Close,
    Reopen,
    /// On a line of a file's diff: in the new file, the old one, or
    /// (an unchanged line) both.
    LineComment {
        path: String,
        new_line: Option<u32>,
        old_line: Option<u32>,
        /// The first line of several, as `(new, old)`.
        start: (Option<u32>, Option<u32>),
        body: String,
    },
    /// In the thread that line comment `to` is in.
    Reply {
        to: u64,
        body: String,
    },
    /// Thread `thread` resolved, or reopened.
    Resolve {
        thread: u64,
        resolved: bool,
    },
    /// Something the host won't do, with what it answers.
    Refused(u16, String),
    /// On issue 2.
    IssueComment(String),
    IssueClose,
    IssueReopen,
    /// A new title, new labels and new assignees: each when it's sent.
    Edit {
        title: Option<String>,
        labels: Option<Vec<String>>,
        assignees: Option<Vec<String>>,
    },
}

impl World {
    fn new(kind: ProviderKind) -> Self {
        Self {
            kind,
            state: "open",
            title: "Pull 1".to_owned(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: vec![("grace", "Ready for a look".to_owned())],
            issue_state: "open",
            issue_comments: vec![("grace", "It crashes on start".to_owned())],
            approved: false,
            changes_requested: false,
            review_message: None,
            merged_with: None,
            lint: "failure",
            head: "feature",
            fork: None,
            fork_gone: false,
            queue: Queue::None,
            queue_entry: None,
            mutations: Vec::new(),
            deletes_merged_branches: false,
            description: "About **feature**.".to_owned(),
            requires_resolved_threads: false,
            threads: Vec::new(),
            next_id: 101,
        }
    }

    /// `who` comments on a line of [`FILE`]: line `new_line` of the new
    /// file, or the removed line `old_line` of the old one. Returns the
    /// new thread's id.
    pub(super) fn start_thread(
        &mut self,
        who: &'static str,
        new_line: Option<u32>,
        old_line: Option<u32>,
        body: &str,
    ) -> u64 {
        self.start_thread_in(FILE, who, new_line, old_line, body)
    }

    /// [`Self::start_thread`] on a line of the file at `path`.
    pub(super) fn start_thread_in(
        &mut self,
        path: &str,
        who: &'static str,
        new_line: Option<u32>,
        old_line: Option<u32>,
        body: &str,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.threads.push(LineThread {
            id,
            path: path.to_owned(),
            new_line,
            old_line,
            new_start: None,
            old_start: None,
            resolved: false,
            comments: vec![(id, who, body.to_owned())],
        });
        id
    }

    /// `who` comments on lines `start` to `end` of the new [`FILE`], as
    /// one comment. Returns the new thread's id.
    pub(super) fn start_thread_on_lines(
        &mut self,
        who: &'static str,
        start: u32,
        end: u32,
        body: &str,
    ) -> u64 {
        let id = self.start_thread(who, Some(end), None, body);
        self.thread_mut(id).expect("just added").new_start = Some(start);
        id
    }

    /// `who` replies in thread `thread`. Returns the reply's id.
    pub(super) fn reply(&mut self, thread: u64, who: &'static str, body: &str) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.thread_mut(thread)
            .expect("the thread is there")
            .comments
            .push((id, who, body.to_owned()));
        id
    }

    /// Resolves thread `thread`, or reopens it.
    pub(super) fn resolve(&mut self, thread: u64, resolved: bool) {
        self.thread_mut(thread)
            .expect("the thread is there")
            .resolved = resolved;
    }

    fn thread_mut(&mut self, id: u64) -> Option<&mut LineThread> {
        self.threads.iter_mut().find(|thread| thread.id == id)
    }

    /// The thread of pull request 1 that comment `id` is in.
    fn thread_of(&self, id: u64) -> Option<&LineThread> {
        self.threads
            .iter()
            .find(|thread| thread.comments.iter().any(|(comment, ..)| *comment == id))
    }

    /// What Bonsai knows thread `id` by on this host: GitHub's and
    /// Bitbucket's first comment, GitLab's discussion, Gitea's first
    /// comment of the review's on that line, Azure DevOps's thread.
    pub(super) fn thread_name(&self, id: u64) -> String {
        match self.kind {
            ProviderKind::GitLab => discussion(id),
            _ => id.to_string(),
        }
    }

    /// When line comment `id` was written: after the conversation's
    /// comments, in the order of the ids.
    fn written_at(id: u64) -> String {
        format!("2026-11-13T10:{:02}:00Z", (id - 100).min(59))
    }

    /// Line comment `id` of `thread` as the host writes it.
    fn line_comment(&self, thread: &LineThread, id: u64) -> String {
        let (_, who, body) = thread
            .comments
            .iter()
            .find(|(comment, ..)| *comment == id)
            .expect("the comment is in the thread");
        let (username, display) = self.person(who);
        let at = Self::written_at(id);
        let body = serde_json::Value::String(body.clone());
        let path = &thread.path;
        let root = thread.id;
        let line = |line: Option<u32>| line.map_or("null".to_owned(), |n| n.to_string());
        match self.kind {
            ProviderKind::GitHub => {
                let (number, side) = match (thread.new_line, thread.old_line) {
                    (Some(new), _) => (new, "RIGHT"),
                    (None, old) => (old.unwrap_or_default(), "LEFT"),
                };
                // A reply names the thread's first comment, whichever
                // comment was replied to.
                let reply = if id == root {
                    String::new()
                } else {
                    format!(r#""in_reply_to_id":{root},"#)
                };
                // A comment on several lines says where they start.
                let start = match (thread.new_start, thread.old_start) {
                    (Some(start), _) => format!(r#""start_line":{start},"start_side":"RIGHT","#),
                    (None, Some(start)) => format!(r#""start_line":{start},"start_side":"LEFT","#),
                    (None, None) => r#""start_line":null,"start_side":null,"#.to_owned(),
                };
                format!(
                    r#"{{"id":{id},"pull_request_review_id":{},{reply}{start}"path":"{path}","line":{number},"side":"{side}","commit_id":"abc1","user":{{"login":"{username}","type":"User"}},"body":{body},"created_at":"{at}"}}"#,
                    id + 1000
                )
            }
            // A note of a discussion, with where on the diff it is.
            ProviderKind::GitLab => {
                // A note on several lines names both ends of them.
                let range = if thread.new_start.is_some() || thread.old_start.is_some() {
                    format!(
                        r#"{{"start":{{"line_code":"s","type":{},"old_line":{},"new_line":{}}},"end":{{"line_code":"e","type":null,"old_line":{},"new_line":{}}}}}"#,
                        if thread.new_start.is_some() {
                            r#""new""#
                        } else {
                            r#""old""#
                        },
                        line(thread.old_start),
                        line(thread.new_start),
                        line(thread.old_line),
                        line(thread.new_line),
                    )
                } else {
                    "null".to_owned()
                };
                format!(
                    r#"{{"id":{id},"type":"DiffNote","body":{body},"system":false,"author":{{"username":"{username}","name":"{display}"}},"created_at":"{at}","resolvable":true,"resolved":{},"position":{{"base_sha":"base0","start_sha":"base0","head_sha":"abc1","position_type":"text","old_path":"{path}","new_path":"{path}","old_line":{},"new_line":{},"line_range":{range}}}}}"#,
                    thread.resolved,
                    line(thread.old_line),
                    line(thread.new_line),
                )
            }
            // Only a thread's first comment says where it is and whether
            // it is resolved; a reply names what it answers.
            ProviderKind::Bitbucket => {
                // `start_from` and `start_to` are where a comment on
                // several lines starts, and null on one line's.
                let inline = format!(
                    r#""inline":{{"path":"{path}","from":{},"to":{},"start_from":{},"start_to":{}}}"#,
                    line(thread.old_line.filter(|_| thread.new_line.is_none())),
                    line(thread.new_line),
                    line(thread.old_start),
                    line(thread.new_start),
                );
                let rest = if id == root {
                    format!(
                        r#""resolution":{}"#,
                        if thread.resolved {
                            r#"{"type":"comment_resolution","user":{"display_name":"Ada","nickname":"ada"},"created_on":"2026-11-13T12:00:00Z"}"#
                        } else {
                            "null"
                        }
                    )
                } else {
                    format!(r#""parent":{{"id":{root}}}"#)
                };
                format!(
                    r#"{{"id":{id},"user":{{"display_name":"{display}","nickname":"{username}"}},"content":{{"raw":{body}}},"deleted":false,"created_on":"{at}",{inline},{rest}}}"#
                )
            }
            // A comment of a review: `position` is the new file's line
            // and `original_position` the old one's, 0 when it isn't on
            // that side. Who resolved its conversation, once someone has.
            ProviderKind::Gitea => format!(
                r#"{{"id":{id},"body":{body},"user":{{"id":{},"login":"{username}","full_name":"{display}"}},"resolver":{},"path":"{path}","commit_id":"abc1","original_commit_id":"abc1","position":{},"original_position":{},"pull_request_review_id":{},"created_at":"{at}","updated_at":"{at}"}}"#,
                user_id(who),
                if thread.resolved {
                    r#"{"id":2,"login":"grace","full_name":"Grace"}"#
                } else {
                    "null"
                },
                thread.new_line.unwrap_or(0),
                thread
                    .old_line
                    .filter(|_| thread.new_line.is_none())
                    .unwrap_or(0),
                review_of(root),
            ),
            // A comment of a thread, numbered from 1 in it.
            ProviderKind::AzureDevOps => {
                let number = thread
                    .comments
                    .iter()
                    .position(|(comment, ..)| *comment == id)
                    .map_or(1, |at| at + 1);
                format!(
                    r#"{{"id":{number},"parentCommentId":{},"author":{{"displayName":"{display}","uniqueName":"{username}"}},"content":{body},"publishedDate":"{at}","commentType":"text"}}"#,
                    usize::from(number > 1)
                )
            }
        }
    }

    /// Thread `thread` whole, as the hosts that have such a thing write
    /// one: GitLab's discussion and Azure DevOps's thread.
    fn thread(&self, thread: &LineThread) -> String {
        let comments: Vec<String> = thread
            .comments
            .iter()
            .map(|(id, ..)| self.line_comment(thread, *id))
            .collect();
        let comments = comments.join(",");
        match self.kind {
            ProviderKind::GitLab => format!(
                r#"{{"id":"{}","individual_note":false,"notes":[{comments}]}}"#,
                discussion(thread.id)
            ),
            ProviderKind::AzureDevOps => {
                let position = |line: u32| format!(r#"{{"line":{line},"offset":1}}"#);
                let place = match (thread.new_line, thread.old_line) {
                    (Some(new), _) => format!(
                        r#""rightFileStart":{},"rightFileEnd":{}"#,
                        position(thread.new_start.unwrap_or(new)),
                        position(new)
                    ),
                    (None, old) => format!(
                        r#""leftFileStart":{},"leftFileEnd":{}"#,
                        position(thread.old_start.or(old).unwrap_or_default()),
                        position(old.unwrap_or_default())
                    ),
                };
                format!(
                    r#"{{"id":{},"publishedDate":"{}","comments":[{comments}],"status":"{}","threadContext":{{"filePath":"/{}",{place}}},"pullRequestThreadContext":{{"iterationContext":{{"firstComparingIteration":1,"secondComparingIteration":1}},"changeTrackingId":1}},"isDeleted":false}}"#,
                    thread.id,
                    Self::written_at(thread.id),
                    if thread.resolved { "fixed" } else { "active" },
                    thread.path,
                )
            }
            _ => unreachable!("{:?} has no thread of its own", self.kind),
        }
    }

    /// Has `host` answer about the changed file and the threads on its
    /// lines, and the conversation with them where the host lists both
    /// together.
    fn publish_threads(&self, host: &Host) {
        let kind = self.kind;
        let each = || {
            self.threads.iter().flat_map(|thread| {
                thread
                    .comments
                    .iter()
                    .map(move |(id, ..)| self.line_comment(thread, *id))
            })
        };
        let general: Vec<String> = (0..self.comments.len()).map(|i| self.comment(i)).collect();
        let unified =
            format!("diff --git a/{FILE} b/{FILE}\n--- a/{FILE}\n+++ b/{FILE}\n{PATCH}\n");
        let patch = serde_json::Value::String(PATCH.to_owned());
        match kind {
            ProviderKind::GitHub => {
                host.set(
                    "/pulls/1/files",
                    format!(
                        r#"[{{"filename":"{FILE}","status":"modified","additions":1,"deletions":1,"patch":{patch}}}]"#
                    ),
                );
                let comments: Vec<String> = each().collect();
                host.set("/pulls/1/comments", list(kind, &comments));
            }
            ProviderKind::GitLab => {
                host.set(
                    "/merge_requests/1/diffs",
                    format!(
                        r#"[{{"old_path":"{FILE}","new_path":"{FILE}","new_file":false,"renamed_file":false,"deleted_file":false,"diff":{patch}}}]"#
                    ),
                );
                // The conversation's comments are discussions of one
                // note, with no place on the diff.
                let mut discussions: Vec<String> = general
                    .iter()
                    .enumerate()
                    .map(|(i, note)| {
                        format!(r#"{{"id":"general{i}","individual_note":true,"notes":[{note}]}}"#)
                    })
                    .collect();
                discussions.extend(self.threads.iter().map(|thread| self.thread(thread)));
                host.set("/merge_requests/1/discussions", list(kind, &discussions));
                // And the notes list has the diff's notes too, newest
                // first.
                let mut notes: Vec<String> = each().collect();
                notes.reverse();
                notes.extend(general.iter().rev().cloned());
                host.set("/merge_requests/1/notes", list(kind, &notes));
            }
            ProviderKind::Bitbucket => {
                host.set(
                    "/pullrequests/1/diffstat",
                    format!(
                        r#"{{"values":[{{"status":"modified","lines_added":1,"lines_removed":1,"old":{{"path":"{FILE}"}},"new":{{"path":"{FILE}"}}}}]}}"#
                    ),
                );
                host.set("/pullrequests/1/diff", unified);
                // One list holds the conversation and the line comments.
                let mut comments = general;
                comments.extend(each());
                host.set("/pullrequests/1/comments", list(kind, &comments));
            }
            ProviderKind::Gitea => {
                host.set(
                    "/pulls/1/files",
                    format!(
                        r#"[{{"filename":"{FILE}","status":"changed","additions":1,"deletions":1}}]"#
                    ),
                );
                host.set("/pulls/1.diff", unified);
                // Each thread is the comments of one review on one line.
                for thread in &self.threads {
                    let comments: Vec<String> = thread
                        .comments
                        .iter()
                        .map(|(id, ..)| self.line_comment(thread, *id))
                        .collect();
                    host.set(
                        key(format!(
                            "/pulls/1/reviews/{}/comments",
                            review_of(thread.id)
                        )),
                        list(kind, &comments),
                    );
                }
            }
            ProviderKind::AzureDevOps => {
                host.set(
                    "/pullRequests/1/iterations",
                    r#"{"value":[{"id":1,"sourceRefCommit":{"commitId":"abc1"}}],"count":1}"#
                        .to_owned(),
                );
                host.set(
                    "/pullRequests/1/iterations/1/changes",
                    format!(
                        r#"{{"changeEntries":[{{"changeTrackingId":1,"changeId":1,"item":{{"objectId":"{}","originalObjectId":"{}","path":"/{FILE}"}},"changeType":"edit"}}]}}"#,
                        NEW_BLOB.0, OLD_BLOB.0
                    ),
                );
                // The changes come with no lines: the file's two blobs
                // do, whole.
                for (id, text) in [OLD_BLOB, NEW_BLOB] {
                    host.set(key(format!("/blobs/{id}?")), text.to_owned());
                }
                // One list holds the conversation's threads and the
                // diff's.
                let mut threads = general;
                threads.extend(self.threads.iter().map(|thread| self.thread(thread)));
                host.set("/pullRequests/1/threads", list(kind, &threads));
            }
        }
    }

    /// The reviews of Gitea's that hold the threads' comments, one a
    /// thread, as its reviews list has them.
    fn comment_reviews(&self) -> Vec<String> {
        self.threads
            .iter()
            .map(|thread| {
                let (_, who, _) = &thread.comments[0];
                let (username, display) = self.person(who);
                format!(
                    r#"{{"id":{},"user":{{"id":{},"login":"{username}","full_name":"{display}"}},"body":"","state":"COMMENT","official":false,"dismissed":false,"comments_count":{},"commit_id":"abc1","submitted_at":"{}"}}"#,
                    review_of(thread.id),
                    user_id(who),
                    thread.comments.len(),
                    Self::written_at(thread.id)
                )
            })
            .collect()
    }

    /// Who `who` is to this host: their name in the API and their name
    /// for people.
    fn person(&self, who: &str) -> (String, String) {
        let display = if who == "ada" { "Ada" } else { "Grace" };
        let username = match self.kind {
            ProviderKind::AzureDevOps => format!("{who}@fabrikam.com"),
            _ => who.to_owned(),
        };
        (username, display.to_owned())
    }

    /// Comment `index` as the host writes it.
    fn comment(&self, index: usize) -> String {
        self.comment_of(&self.comments, index)
    }

    /// Comment `index` of `comments` as the host writes it.
    fn comment_of(&self, comments: &[(&'static str, String)], index: usize) -> String {
        let (who, body) = &comments[index];
        let (username, display) = self.person(who);
        let id = index + 1;
        let at = format!("2026-11-12T1{index}:00:00Z");
        let body = serde_json::Value::String(body.clone());
        match self.kind {
            ProviderKind::GitHub => format!(
                r#"{{"id":{id},"user":{{"login":"{username}","type":"User"}},"body":{body},"created_at":"{at}"}}"#
            ),
            ProviderKind::GitLab => format!(
                r#"{{"id":{id},"body":{body},"system":false,"author":{{"username":"{username}","name":"{display}"}},"created_at":"{at}"}}"#
            ),
            ProviderKind::Bitbucket => format!(
                r#"{{"id":{id},"user":{{"display_name":"{display}","nickname":"{username}"}},"content":{{"raw":{body}}},"deleted":false,"created_on":"{at}"}}"#
            ),
            ProviderKind::Gitea => format!(
                r#"{{"id":{id},"user":{{"id":{id},"login":"{username}","full_name":"{display}"}},"body":{body},"created_at":"{at}"}}"#
            ),
            ProviderKind::AzureDevOps => format!(
                r#"{{"id":{id},"publishedDate":"{at}","comments":[{{"id":1,"parentCommentId":0,"author":{{"displayName":"{display}","uniqueName":"{username}"}},"content":{body},"publishedDate":"{at}","commentType":"text"}}],"status":"active","threadContext":null,"isDeleted":false}}"#
            ),
        }
    }

    /// The pull request as the host writes it now.
    fn pull(&self) -> String {
        let mut pull = pull(self.kind, self.state).replace(
            r#""About **feature**.""#,
            &serde_json::Value::String(self.description.clone()).to_string(),
        );
        if self.kind == ProviderKind::GitLab {
            // Set to board the train once its pipeline passes, and
            // waiting for it while it runs, on a project with trains.
            let boarding = self.queue == Queue::Boarding;
            let status = if self.queue != Queue::None && self.lint == "pending" {
                "ci_still_running"
            } else {
                "mergeable"
            };
            pull = pull.replace(
                r#""detailed_merge_status":"mergeable""#,
                &format!(
                    r#""detailed_merge_status":"{status}","merge_when_pipeline_succeeds":{boarding},"auto_merge_strategy":{}"#,
                    if boarding {
                        r#""add_to_merge_train_when_checks_pass""#
                    } else {
                        "null"
                    }
                ),
            );
        }
        if self.kind == ProviderKind::GitHub {
            pull = pull.replace(
                r#""head":{"ref":"feature""#,
                &format!(r#""head":{{"ref":"{}""#, self.head),
            );
        }
        pull = pull.replace(
            r#""title":"Pull 1""#,
            &format!(
                r#""title":{}"#,
                serde_json::Value::String(self.title.clone())
            ),
        );
        // Its labels and who it is assigned to, as each host with them
        // writes them.
        let labels: Vec<String> = self
            .labels
            .iter()
            .map(|name| match self.kind {
                ProviderKind::GitLab => format!(r#""{name}""#),
                _ => format!(
                    r#"{{"id":{},"name":"{name}","color":"d73a4a"}}"#,
                    label_id(name)
                ),
            })
            .collect();
        let assignees: Vec<String> = self
            .assignees
            .iter()
            .map(|who| {
                let (username, display) = self.person(who);
                match self.kind {
                    ProviderKind::GitHub => format!(r#"{{"login":"{username}"}}"#),
                    ProviderKind::GitLab => format!(
                        r#"{{"username":"{username}","name":"{display}","avatar_url":null}}"#
                    ),
                    _ => format!(
                        r#"{{"id":{},"login":"{username}","full_name":"{display}"}}"#,
                        user_id(who)
                    ),
                }
            })
            .collect();
        if matches!(
            self.kind,
            ProviderKind::GitHub | ProviderKind::GitLab | ProviderKind::Gitea
        ) {
            assert!(pull.contains(r#""labels":[]"#), "{pull}");
            pull = pull.replace(
                r#""labels":[]"#,
                &format!(
                    r#""labels":[{}],"assignees":[{}]"#,
                    labels.join(","),
                    assignees.join(",")
                ),
            );
        }
        if self.fork.is_some() {
            // Where each host says whose repository the branch is in:
            // Grace's fork, or nothing once the fork is gone.
            let gone = self.fork_gone;
            let (own, fork) = match self.kind {
                ProviderKind::GitHub => (
                    r#""repo":{"full_name":"ada/engine"}"#,
                    if gone {
                        r#""repo":null,"label":"grace:feature""#
                    } else {
                        r#""repo":{"full_name":"grace/engine"}"#
                    },
                ),
                // Gitea's label is the branch alone.
                ProviderKind::Gitea => (
                    r#""repo":{"full_name":"ada/engine"}"#,
                    if gone {
                        r#""repo":null,"label":"feature""#
                    } else {
                        r#""repo":{"full_name":"grace/engine"}"#
                    },
                ),
                ProviderKind::GitLab => (
                    r#""source_project_id":1"#,
                    if gone {
                        r#""source_project_id":null"#
                    } else {
                        r#""source_project_id":2"#
                    },
                ),
                ProviderKind::Bitbucket => (
                    r#""repository":{"full_name":"ada/engine"}"#,
                    if gone {
                        r#""repository":null"#
                    } else {
                        r#""repository":{"full_name":"grace/engine"}"#
                    },
                ),
                ProviderKind::AzureDevOps => (
                    r#""sourceRefName":"refs/heads/feature""#,
                    r#""sourceRefName":"refs/heads/feature","forkSource":{"name":"refs/heads/feature","repository":{"id":"f0f0a1b2","name":"engine-fork","project":{"id":"a7573007","name":"Fiber"}}}"#,
                ),
            };
            assert!(pull.contains(own), "{pull}");
            pull = pull.replacen(own, fork, 1);
        }
        if !self.approved && !self.changes_requested {
            return pull;
        }
        // Bitbucket and Azure DevOps keep who approved, or asked for
        // changes, in the pull request itself.
        let approved = self.approved;
        match self.kind {
            ProviderKind::Bitbucket => pull.replace(
                r#""participants":[]"#,
                &format!(
                    r#""participants":[{{"user":{{"uuid":"{{a-1}}","display_name":"Ada","nickname":"ada"}},"role":"PARTICIPANT","approved":{approved},"state":"{}","participated_on":"2026-11-12T15:00:00Z"}}]"#,
                    if approved {
                        "approved"
                    } else {
                        "changes_requested"
                    }
                ),
            ),
            ProviderKind::AzureDevOps => pull.replace(
                r#""reviewers":[]"#,
                &format!(
                    r#""reviewers":[{{"id":"d6245f20","vote":{},"displayName":"Ada","uniqueName":"ada@fabrikam.com"}}]"#,
                    if approved { 10 } else { -5 }
                ),
            ),
            _ => pull,
        }
    }

    /// Issue 2 as the host writes it now, on the hosts whose issues the
    /// flows cover.
    fn issue(&self) -> Option<String> {
        let state = self.issue_state;
        let comments = self.issue_comments.len();
        match self.kind {
            ProviderKind::GitHub => Some(format!(
                r#"{{"number":2,"title":"Issue 2","body":"Start it twice.","user":{{"login":"grace"}},"state":"{state}","labels":[],"assignees":[],"comments":{comments},"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","html_url":"https://github.com/ada/engine/issues/2"}}"#
            )),
            ProviderKind::GitLab => Some(format!(
                r#"{{"iid":2,"title":"Issue 2","description":"Start it twice.","author":{{"username":"grace","name":"Grace","avatar_url":null}},"state":"{}","labels":[],"assignees":[],"user_notes_count":{comments},"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","web_url":"https://gitlab.com/ada/engine/-/issues/2"}}"#,
                if state == "open" { "opened" } else { state }
            )),
            ProviderKind::Gitea => Some(format!(
                r#"{{"number":2,"title":"Issue 2","body":"Start it twice.","user":{{"id":2,"login":"grace","full_name":"Grace"}},"state":"{state}","labels":[],"assignees":null,"milestone":null,"comments":{comments},"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","html_url":"https://codeberg.org/ada/engine/issues/2","pull_request":null}}"#
            )),
            ProviderKind::Bitbucket | ProviderKind::AzureDevOps => None,
        }
    }

    /// Has `host` answer about issue 2 with what this holds.
    fn publish_issue(&self, host: &Host) {
        let Some(issue) = self.issue() else {
            return;
        };
        let kind = self.kind;
        let open: Vec<String> = (self.issue_state == "open")
            .then(|| issue.clone())
            .into_iter()
            .collect();
        let mut order: Vec<usize> = (0..self.issue_comments.len()).collect();
        // GitLab's notes are asked for newest first.
        if kind == ProviderKind::GitLab {
            order.reverse();
        }
        let comments: Vec<String> = order
            .iter()
            .map(|i| self.comment_of(&self.issue_comments, *i))
            .collect();
        let (open_key, any_key, notes_key) = match kind {
            ProviderKind::GitLab => ("/issues?state=opened", "/issues?", "/issues/2/notes"),
            _ => (
                "/issues?state=open",
                "/repos/ada/engine/issues?",
                "/issues/2/comments",
            ),
        };
        host.set(open_key, list(kind, &open));
        host.set(any_key, list(kind, std::slice::from_ref(&issue)));
        host.set("/issues/2", issue);
        host.set(notes_key, list(kind, &comments));
    }

    /// Has `host` answer with what this holds.
    fn publish(&self, host: &Host) {
        self.publish_issue(host);
        let kind = self.kind;
        let all: Vec<usize> = (0..self.comments.len()).collect();
        let comments = |order: &[usize]| {
            let comments: Vec<String> = order.iter().map(|i| self.comment(*i)).collect();
            list(kind, &comments)
        };
        let open: Vec<String> = (self.state == "open")
            .then(|| self.pull())
            .into_iter()
            .collect();
        let any = [self.pull()];
        publish_runs(kind, host);
        match kind {
            ProviderKind::GitHub => {
                host.set(
                    "/repos/ada/engine/labels",
                    r#"[{"id":7,"name":"bug","color":"d73a4a"},{"id":8,"name":"docs","color":"0075ca"}]"#
                        .to_owned(),
                );
                host.set("/pulls?state=open", list(kind, &open));
                host.set("/repos/ada/engine/pulls?", list(kind, &any));
                host.set("/pulls/1", self.pull());
                host.set("/issues/1/comments", comments(&all));
                let message =
                    serde_json::Value::String(self.review_message.clone().unwrap_or_default());
                host.set(
                    "/pulls/1/reviews",
                    if self.approved || self.changes_requested {
                        format!(
                            r#"[{{"id":5,"user":{{"login":"ada","type":"User"}},"body":{message},"state":"{}","commit_id":"abc1","submitted_at":"2026-11-12T15:00:00Z"}}]"#,
                            if self.approved {
                                "APPROVED"
                            } else {
                                "CHANGES_REQUESTED"
                            }
                        )
                    } else {
                        "[]".to_owned()
                    },
                );
                host.set(
                    "/commits/abc1/check-runs",
                    format!(
                        r#"{{"total_count":2,"check_runs":[{{"id":1,"name":"core","status":"completed","conclusion":"success","html_url":null}},{{"id":2,"name":"lint",{},"html_url":null}}]}}"#,
                        match self.lint {
                            "pending" => r#""status":"in_progress","conclusion":null"#.to_owned(),
                            done => format!(r#""status":"completed","conclusion":"{done}""#),
                        }
                    ),
                );
                host.set(
                    "/commits/abc1/status",
                    r#"{"state":"success","statuses":[]}"#.to_owned(),
                );
                host.set(
                    "/repos/ada/engine",
                    format!(
                        r#"{{"delete_branch_on_merge":{}}}"#,
                        self.deletes_merged_branches
                    ),
                );
            }
            ProviderKind::GitLab => {
                // Before the merge request's own route, which their paths end
                // with too: the project, with merge trains when it has a queue; the
                // merge request's car on its branch's train, behind as
                // many others as its place says.
                host.set(
                    "/projects/ada%2Fengine",
                    format!(
                        r#"{{"id":1,"path_with_namespace":"ada/engine","merge_trains_enabled":{}}}"#,
                        self.queue != Queue::None
                    ),
                );
                let car = |id: u32, iid: u32| {
                    format!(
                        r#"{{"id":{id},"merge_request":{{"iid":{iid}}},"target_branch":"main","status":"fresh"}}"#
                    )
                };
                host.set("/merge_trains/merge_requests/1", car(500, 1));
                match self.queue {
                    Queue::At(position) if self.state == "open" => {
                        host.set_missing("/merge_trains/merge_requests/1", false);
                        let mut cars: Vec<String> =
                            (1..position).map(|ahead| car(ahead, 100 + ahead)).collect();
                        cars.push(car(500, 1));
                        host.set("/merge_trains/main", list(kind, &cars));
                    }
                    _ => host.set_missing("/merge_trains/merge_requests/1", true),
                }
                host.set(
                    "/projects/ada%2Fengine/labels",
                    r##"[{"id":7,"name":"bug","color":"#d73a4a"},{"id":8,"name":"docs","color":"#0075ca"}]"##
                        .to_owned(),
                );
                // Who people are, by username: GitLab assigns by id.
                host.set(
                    "users?username=grace",
                    r#"[{"id":2,"username":"grace","name":"Grace"}]"#.to_owned(),
                );
                host.set(
                    "users?username=ada",
                    r#"[{"id":1,"username":"ada","name":"Ada"}]"#.to_owned(),
                );
                // Grace's fork, which the merge request names by its id,
                // while there is one.
                host.set(
                    "/api/v4/projects/2",
                    r#"{"id":2,"path":"engine","path_with_namespace":"grace/engine","namespace":{"id":5,"full_path":"grace"},"http_url_to_repo":"https://gitlab.com/grace/engine.git","ssh_url_to_repo":"git@gitlab.com:grace/engine.git","web_url":"https://gitlab.com/grace/engine"}"#
                        .to_owned(),
                );
                host.set_missing("/api/v4/projects/2", self.fork.is_none() || self.fork_gone);
                // Whose token it is: GitLab's 401s are told apart by it.
                host.set(
                    "/api/v4/user",
                    r#"{"id":1,"username":"ada","name":"Ada","avatar_url":null}"#.to_owned(),
                );
                host.set("/merge_requests?state=opened", list(kind, &open));
                host.set("/merge_requests?", list(kind, &any));
                host.set("/merge_requests/1", self.pull());
                // Newest first, as they're asked for.
                let newest: Vec<usize> = all.iter().rev().copied().collect();
                host.set("/merge_requests/1/notes", comments(&newest));
                // Requesting changes through the API needs GitLab 19.2.
                host.set(
                    "/api/v4/version",
                    r#"{"version":"19.2.0-ee","revision":"abc"}"#.to_owned(),
                );
                host.set(
                    "/merge_requests/1/reviewers",
                    if self.changes_requested {
                        r#"[{"user":{"id":1,"username":"ada","name":"Ada","avatar_url":null},"state":"requested_changes","created_at":"2026-11-12T15:00:00Z"}]"#
                    } else {
                        "[]"
                    }
                    .to_owned(),
                );
                host.set(
                    "/merge_requests/1/approvals",
                    if self.approved {
                        r#"{"approvals_required":0,"approvals_left":0,"approved_by":[{"user":{"id":1,"username":"ada","name":"Ada","avatar_url":null}}]}"#
                    } else {
                        r#"{"approvals_required":0,"approvals_left":0,"approved_by":[]}"#
                    }
                    .to_owned(),
                );
                host.set(
                    "/repository/commits/abc1/statuses",
                    format!(
                        r#"[{{"id":1,"name":"core","status":"success","target_url":null}},{{"id":2,"name":"lint","status":"{}","target_url":null}}]"#,
                        match self.lint {
                            "pending" => "running",
                            "failure" => "failed",
                            done => done,
                        }
                    ),
                );
            }
            ProviderKind::Bitbucket => {
                // Closed and All name the merged state; Open doesn't.
                host.set("state=MERGED", list(kind, &any));
                host.set("/pullrequests?", list(kind, &open));
                host.set("/pullrequests/1", self.pull());
                host.set("/pullrequests/1/comments", comments(&all));
                host.set(
                    "/commit/abc1/statuses",
                    format!(
                        r#"{{"values":[{{"key":"core","name":"core","state":"SUCCESSFUL"}},{{"key":"lint","name":"lint","state":"{}"}}]}}"#,
                        match self.lint {
                            "pending" => "INPROGRESS",
                            "failure" => "FAILED",
                            _ => "SUCCESSFUL",
                        }
                    ),
                );
                host.set(
                    "/2.0/user",
                    r#"{"type":"user","uuid":"{a-1}","username":"ada","nickname":"ada","display_name":"Ada","account_id":"5f"}"#
                        .to_owned(),
                );
            }
            ProviderKind::Gitea => {
                host.set("/pulls?state=open", list(kind, &open));
                host.set("/repos/ada/engine/pulls?", list(kind, &any));
                host.set("/pulls/1", self.pull());
                host.set("/issues/1/comments", comments(&all));
                let message =
                    serde_json::Value::String(self.review_message.clone().unwrap_or_default());
                // Her verdict, then the reviews the line comments are in.
                let mut reviews: Vec<String> = (self.approved || self.changes_requested)
                    .then(|| {
                        format!(
                            r#"{{"id":5,"user":{{"id":1,"login":"ada","full_name":"Ada"}},"body":{message},"state":"{}","official":true,"dismissed":false,"comments_count":0,"submitted_at":"2026-11-12T15:00:00Z"}}"#,
                            if self.approved {
                                "APPROVED"
                            } else {
                                "REQUEST_CHANGES"
                            }
                        )
                    })
                    .into_iter()
                    .collect();
                reviews.extend(self.comment_reviews());
                host.set("/pulls/1/reviews", list(kind, &reviews));
                host.set(
                    "/commits/abc1/status",
                    format!(
                        r#"{{"state":"{lint}","statuses":[{{"context":"core","status":"success","target_url":""}},{{"context":"lint","status":"{lint}","target_url":""}}]}}"#,
                        lint = self.lint
                    ),
                );
                host.set(
                    "/repos/ada/engine",
                    r#"{"full_name":"ada/engine","name":"engine","owner":{"login":"ada"},"private":false,"fork":false,"default_branch":"main","default_delete_branch_after_merge":false,"clone_url":"https://codeberg.org/ada/engine.git","ssh_url":"git@codeberg.org:ada/engine.git","html_url":"https://codeberg.org/ada/engine","updated_at":"2026-11-30T09:00:00Z","permissions":{"admin":true,"push":true,"pull":true}}"#
                        .to_owned(),
                );
                host.set(
                    "/branches/main",
                    r#"{"name":"main","protected":false}"#.to_owned(),
                );
                host.set(
                    "/repos/ada/engine/labels",
                    r#"[{"id":7,"name":"bug","color":"d73a4a"},{"id":8,"name":"docs","color":"0075ca"}]"#
                        .to_owned(),
                );
            }
            ProviderKind::AzureDevOps => {
                host.set("searchCriteria.status=active", list(kind, &open));
                host.set("/pullrequests?", list(kind, &any));
                host.set("/pullRequests/1", self.pull());
                host.set("/pullRequests/1/threads", comments(&all));
                // Grace's fork, which the pull request names by its id,
                // while it can be read.
                host.set(
                    "/git/repositories/f0f0a1b2",
                    r#"{"id":"f0f0a1b2","name":"engine-fork","project":{"id":"a7573007","name":"Fiber"},"remoteUrl":"https://fabrikam@dev.azure.com/fabrikam/Fiber/_git/engine-fork","sshUrl":"git@ssh.dev.azure.com:v3/fabrikam/Fiber/engine-fork","isFork":true}"#
                        .to_owned(),
                );
                host.set_missing("/git/repositories/f0f0a1b2", self.fork != Some(true));
                host.set(
                    "/git/repositories/engine",
                    r#"{"id":"3411ebc1","name":"engine","project":{"id":"a7573007","name":"Fiber"},"defaultBranch":"refs/heads/main","remoteUrl":"https://fabrikam@dev.azure.com/fabrikam/Fiber/_git/engine"}"#
                        .to_owned(),
                );
                // The pull request's validation builds, on its merge
                // commit.
                host.set(
                    "branchName=refs%2Fpull%2F1%2Fmerge",
                    format!(
                        r#"{{"count":2,"value":[{{"id":411,"status":"completed","result":"succeeded","sourceBranch":"refs/pull/1/merge","sourceVersion":"m1","definition":{{"id":9,"name":"core"}}}},{{"id":412,{},"sourceBranch":"refs/pull/1/merge","sourceVersion":"m1","definition":{{"id":10,"name":"lint"}}}}]}}"#,
                        match self.lint {
                            "pending" => r#""status":"inProgress""#,
                            "failure" => r#""status":"completed","result":"failed""#,
                            _ => r#""status":"completed","result":"succeeded""#,
                        }
                    ),
                );
                host.set(
                    "/connectionData",
                    r#"{"authenticatedUser":{"id":"d6245f20","descriptor":"Microsoft.IdentityModel.Claims.ClaimsIdentity;ada@fabrikam.com","providerDisplayName":"Ada","isActive":true,"properties":{"Account":{"$type":"System.String","$value":"ada@fabrikam.com"}}},"instanceId":"e22ddea7","deploymentType":"hosted"}"#
                        .to_owned(),
                );
            }
        }
        // After the conversation, which some hosts list them with.
        self.publish_threads(host);
    }

    /// What GitHub's GraphQL API answers `request` with, changed by it
    /// when it is a mutation.
    fn graphql(&mut self, request: &Request) -> String {
        let sent: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let query = sent["query"].as_str().unwrap_or_default();
        if query.contains("enqueuePullRequest") {
            self.mutations.push("enqueuePullRequest");
            assert_eq!(sent["variables"]["id"], "PR_1");
            if self.queue == Queue::None {
                return r#"{"data":null,"errors":[{"message":"The base branch has no merge queue"}]}"#
                    .to_owned();
            }
            self.queue = Queue::At(1);
            return r#"{"data":{"enqueuePullRequest":{"mergeQueueEntry":{"position":1}}}}"#
                .to_owned();
        }
        if query.contains("dequeuePullRequest") {
            self.mutations.push("dequeuePullRequest");
            assert_eq!(sent["variables"]["id"], "PR_1");
            if !matches!(self.queue, Queue::At(_)) {
                return r#"{"data":null,"errors":[{"message":"The pull request is not in the merge queue"}]}"#
                    .to_owned();
            }
            self.queue = Queue::Empty;
            return r#"{"data":{"dequeuePullRequest":{"mergeQueueEntry":null}}}"#.to_owned();
        }
        if query.contains("mergeStateStatus") {
            return self.readiness();
        }
        // How the queue numbers its places: its first entry is 1.
        if query.contains("mergeQueue { entries(first: 1)") {
            return r#"{"data":{"repository":{"pullRequest":{"mergeQueueEntry":{"mergeQueue":{"entries":{"nodes":[{"position":1}]}}}}}}}"#
                .to_owned();
        }
        // A review thread is resolved, or reopened, by its node id.
        // (`unresolveReviewThread` has the other's name in it.)
        for (mutation, resolved) in [
            ("unresolveReviewThread", false),
            ("resolveReviewThread", true),
        ] {
            if query.contains(mutation) {
                self.mutations.push(mutation);
                let node = sent["variables"]["id"].as_str().unwrap_or_default();
                let found = node
                    .strip_prefix("PRRT_")
                    .and_then(|id| id.parse().ok())
                    .and_then(|id| self.thread_mut(id));
                let Some(thread) = found else {
                    return format!(
                        r#"{{"data":{{"{mutation}":null}},"errors":[{{"type":"NOT_FOUND","message":"Could not resolve to a node with the global id of '{node}'."}}]}}"#
                    );
                };
                thread.resolved = resolved;
                return format!(r#"{{"data":{{"{mutation}":{{"thread":{{"id":"{node}"}}}}}}}}"#);
            }
        }
        // The review threads, a page of [`THREADS_A_PAGE`] at a time,
        // each with whether it is resolved and its first comment.
        if query.contains("reviewThreads(") {
            let from = sent["variables"]["after"]
                .as_str()
                .and_then(|cursor| cursor.parse::<usize>().ok())
                .unwrap_or(0);
            let end = (from + THREADS_A_PAGE).min(self.threads.len());
            let nodes: Vec<String> = self.threads[from.min(end)..end]
                .iter()
                .map(|thread| {
                    format!(
                        r#"{{"id":"PRRT_{id}","isResolved":{},"comments":{{"nodes":[{{"databaseId":{id}}}]}}}}"#,
                        thread.resolved,
                        id = thread.id
                    )
                })
                .collect();
            return format!(
                r#"{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"pageInfo":{{"hasNextPage":{},"endCursor":"{end}"}},"nodes":[{}]}}}}}}}}}}"#,
                end < self.threads.len(),
                nodes.join(",")
            );
        }
        if query.contains("pullRequest(number: $number) { id }") {
            return r#"{"data":{"repository":{"pullRequest":{"id":"PR_1"}}}}"#.to_owned();
        }
        r#"{"data":{}}"#.to_owned()
    }

    /// GitHub's answer about the pull request's merge.
    fn readiness(&self) -> String {
        let (cross, can_modify, head) = match self.fork {
            Some(_) if self.fork_gone => (true, false, "null"),
            Some(can_modify) => (
                true,
                can_modify,
                r#"{"url":"https://github.com/grace/engine","sshUrl":"git@github.com:grace/engine.git","owner":{"login":"grace"}}"#,
            ),
            None => (
                false,
                false,
                r#"{"url":"https://github.com/ada/engine","sshUrl":"git@github.com:ada/engine.git","owner":{"login":"ada"}}"#,
            ),
        };
        let (enabled, queued, entry) = match self.queue {
            Queue::None => (false, false, "null".to_owned()),
            Queue::Empty | Queue::Boarding => (true, false, "null".to_owned()),
            Queue::At(position) => (
                true,
                true,
                match self.queue_entry {
                    Some((state, estimate)) => format!(
                        r#"{{"position":{position},"state":"{state}","estimatedTimeToMerge":{}}}"#,
                        estimate.map_or("null".to_owned(), |e| e.to_string())
                    ),
                    None => format!(
                        r#"{{"position":{position},"state":"QUEUED","estimatedTimeToMerge":null}}"#
                    ),
                },
            ),
        };
        // The queue holds open pull requests alone.
        let (queued, entry) = if self.state == "open" {
            (queued, entry)
        } else {
            (false, "null".to_owned())
        };
        let state = self.state.to_uppercase();
        // The first [`THREADS_A_PAGE`] review threads, and whether there
        // are more: GitHub gives no more than that at once.
        let threads: Vec<String> = self
            .threads
            .iter()
            .take(THREADS_A_PAGE)
            .map(|thread| format!(r#"{{"isResolved":{}}}"#, thread.resolved))
            .collect();
        let threads = threads.join(",");
        let more = self.threads.len() > THREADS_A_PAGE;
        let rule = if self.requires_resolved_threads {
            r#"{"requiredApprovingReviewCount":null,"requiredStatusCheckContexts":[],"requiresConversationResolution":true}"#
        } else {
            "null"
        };
        let merge_state = if self.requires_resolved_threads
            && self.threads.iter().any(|thread| !thread.resolved)
        {
            "BLOCKED"
        } else {
            "CLEAN"
        };
        format!(
            r#"{{"data":{{"repository":{{"viewerPermission":"ADMIN","pullRequest":{{"state":"{state}","isDraft":false,"viewerCanMergeAsAdmin":false,"isCrossRepository":{cross},"maintainerCanModify":{can_modify},"headRepository":{head},"mergeable":"MERGEABLE","mergeStateStatus":"{merge_state}","reviewDecision":null,"isMergeQueueEnabled":{enabled},"isInMergeQueue":{queued},"mergeQueueEntry":{entry},"baseRefName":"main","baseRef":{{"refUpdateRule":{rule}}},"reviewRequests":{{"nodes":[]}},"latestOpinionatedReviews":{{"nodes":[]}},"reviewThreads":{{"pageInfo":{{"hasNextPage":{more},"endCursor":"{THREADS_A_PAGE}"}},"nodes":[{threads}]}},"commits":{{"nodes":[{{"commit":{{"statusCheckRollup":null}}}}]}}}}}}}}}}"#
        )
    }

    /// What `request` asks about the threads on the diff's lines, when
    /// it is about them: each host in its own words.
    fn thread_write(
        &self,
        request: &Request,
        path: &str,
        sent: &serde_json::Value,
    ) -> Option<Write> {
        use bonsai_providers::Method;
        let post = request.method == Method::Post;
        let text = |pointer: &str| {
            sent.pointer(pointer)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned()
        };
        let line = |pointer: &str| {
            sent.pointer(pointer)
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
        };
        // The id between `before` and `after` in the path.
        let between = |before: &str, after: &str| -> Option<&str> {
            let rest = path.split_once(before)?.1;
            let id = rest.strip_suffix(after)?;
            (!id.is_empty() && !id.contains('/')).then_some(id)
        };
        let number = |before: &str, after: &str| -> Option<u64> {
            between(before, after).and_then(|id| id.parse().ok())
        };
        let unprocessable =
            |why: &str| Write::Refused(422, format!(r#"{{"message":"{why}","status":"422"}}"#));
        match self.kind {
            ProviderKind::GitHub => {
                if post && path.ends_with("/pulls/1/comments") {
                    // A comment is on the commit it was written at.
                    if text("/commit_id") != "abc1" {
                        return Some(unprocessable("commit_id is not part of the pull request"));
                    }
                    let (new_line, old_line) = match text("/side").as_str() {
                        "LEFT" => (None, line("/line")),
                        _ => (line("/line"), None),
                    };
                    let start = match text("/start_side").as_str() {
                        "LEFT" => (None, line("/start_line")),
                        _ => (line("/start_line"), None),
                    };
                    Some(Write::LineComment {
                        path: text("/path"),
                        new_line,
                        old_line,
                        start,
                        body: text("/body"),
                    })
                } else if post && let Some(to) = number("/pulls/1/comments/", "/replies") {
                    // Only a thread's first comment takes replies.
                    Some(if self.threads.iter().any(|thread| thread.id == to) {
                        Write::Reply {
                            to,
                            body: text("/body"),
                        }
                    } else if self.thread_of(to).is_some() {
                        unprocessable("Replies to replies are not supported")
                    } else {
                        Write::Refused(404, r#"{"message":"Not Found","status":"404"}"#.to_owned())
                    })
                } else {
                    None
                }
            }
            ProviderKind::GitLab => {
                let put = request.method == Method::Put;
                if post && path.ends_with("/merge_requests/1/discussions") {
                    // A note on the diff says which versions it is of.
                    let placed = text("/position/position_type") == "text"
                        && text("/position/base_sha") == "base0"
                        && text("/position/start_sha") == "base0"
                        && text("/position/head_sha") == "abc1"
                        && (line("/position/new_line").is_some()
                            || line("/position/old_line").is_some());
                    Some(if placed {
                        Write::LineComment {
                            path: text("/position/new_path"),
                            new_line: line("/position/new_line"),
                            old_line: line("/position/old_line"),
                            start: (
                                line("/position/line_range/start/new_line"),
                                line("/position/line_range/start/old_line"),
                            ),
                            body: text("/body"),
                        }
                    } else {
                        Write::Refused(
                            400,
                            r#"{"message":"400 Bad request - Note {:line_code=>[\"can't be blank\", \"must be a valid line code\"]}"}"#
                                .to_owned(),
                        )
                    })
                } else if let Some(name) =
                    between("/merge_requests/1/discussions/", "/notes").filter(|_| post)
                {
                    Some(
                        match self.threads.iter().find(|t| discussion(t.id) == name) {
                            Some(thread) => Write::Reply {
                                to: thread.id,
                                body: text("/body"),
                            },
                            None => Write::Refused(
                                404,
                                r#"{"message":"404 Discussion Not Found"}"#.to_owned(),
                            ),
                        },
                    )
                } else if let Some(name) =
                    between("/merge_requests/1/discussions/", "").filter(|_| put)
                {
                    let resolved = request.url.contains("resolved=true");
                    Some(
                        match self.threads.iter().find(|t| discussion(t.id) == name) {
                            Some(thread) => Write::Resolve {
                                thread: thread.id,
                                resolved,
                            },
                            None => Write::Refused(
                                404,
                                r#"{"message":"404 Discussion Not Found"}"#.to_owned(),
                            ),
                        },
                    )
                } else {
                    None
                }
            }
            ProviderKind::Bitbucket => {
                let error = |status: u16, why: &str| {
                    Write::Refused(
                        status,
                        format!(r#"{{"type":"error","error":{{"message":"{why}"}}}}"#),
                    )
                };
                if post && path.ends_with("/pullrequests/1/comments") {
                    if sent.get("inline").is_some_and(|inline| !inline.is_null()) {
                        // Several lines start before the line they end
                        // at, on a side the comment is on.
                        let ends = [
                            (line("/inline/start_to"), line("/inline/to")),
                            (line("/inline/start_from"), line("/inline/from")),
                        ];
                        let misplaced = ends.iter().any(|(start, end)| match (start, end) {
                            (Some(start), Some(end)) => start >= end,
                            (Some(_), None) => true,
                            _ => false,
                        });
                        if misplaced {
                            return Some(error(
                                400,
                                "A multi-line comment starts before the line it ends at.",
                            ));
                        }
                        Some(Write::LineComment {
                            path: text("/inline/path"),
                            new_line: line("/inline/to"),
                            old_line: line("/inline/from"),
                            start: (line("/inline/start_to"), line("/inline/start_from")),
                            body: text("/content/raw"),
                        })
                    } else {
                        // A reply names the comment it answers; one that
                        // names none is the conversation's.
                        let to = sent.pointer("/parent/id")?.as_u64()?;
                        Some(if self.thread_of(to).is_some() {
                            Write::Reply {
                                to,
                                body: text("/content/raw"),
                            }
                        } else {
                            error(404, "No such comment.")
                        })
                    }
                } else if let Some(id) = number("/pullrequests/1/comments/", "/resolve") {
                    let resolved = post;
                    let thread = self.threads.iter().find(|thread| thread.id == id);
                    Some(match thread {
                        // Only a thread's first comment is resolved.
                        None if self.thread_of(id).is_some() => {
                            error(403, "Only a top-level comment can be resolved.")
                        }
                        None => error(404, "No such comment."),
                        Some(thread) if resolved && thread.resolved => {
                            error(409, "This comment is already resolved.")
                        }
                        Some(thread) if !resolved && !thread.resolved => {
                            error(404, "This comment isn't resolved.")
                        }
                        Some(_) => Write::Resolve {
                            thread: id,
                            resolved,
                        },
                    })
                } else {
                    None
                }
            }
            ProviderKind::Gitea => {
                // A line comment is a review with one comment in it.
                // Gitea's API takes no reply to one, and resolves none.
                let commented = post
                    && path.ends_with("/pulls/1/reviews")
                    && text("/event") == "COMMENT"
                    && sent.pointer("/comments/0").is_some();
                commented.then(|| {
                    if text("/commit_id") == "abc1" {
                        Write::LineComment {
                            path: text("/comments/0/path"),
                            new_line: line("/comments/0/new_position"),
                            old_line: line("/comments/0/old_position"),
                            start: (None, None),
                            body: text("/comments/0/body"),
                        }
                    } else {
                        unprocessable("commit_id is not the pull request's head")
                    }
                })
            }
            ProviderKind::AzureDevOps => {
                let patched = request.method == Method::Patch;
                let context = sent
                    .get("threadContext")
                    .filter(|context| !context.is_null());
                if post && path.ends_with("/pullRequests/1/threads") && context.is_some() {
                    // A thread on a file is on lines of one side of it:
                    // from a first position to a last, each a line of
                    // that file and a character of the line, counted
                    // from 1, under the file's path from the root.
                    let side = |start: &str, end: &str, lines: u32| {
                        let at = |name: &str| {
                            let position = format!("/threadContext/{name}");
                            (
                                line(&format!("{position}/line")),
                                line(&format!("{position}/offset")),
                            )
                        };
                        match (at(start), at(end)) {
                            ((None, None), (None, None)) => Ok(None),
                            ((Some(first), Some(_)), (Some(last), Some(_)))
                                if first <= last && last <= lines =>
                            {
                                Ok(Some((first, last)))
                            }
                            _ => Err(()),
                        }
                    };
                    let old_lines = u32::try_from(OLD_BLOB.1.lines().count()).unwrap_or(0);
                    let new_lines = u32::try_from(NEW_BLOB.1.lines().count()).unwrap_or(0);
                    let right = side("rightFileStart", "rightFileEnd", new_lines);
                    let left = side("leftFileStart", "leftFileEnd", old_lines);
                    let file = text("/threadContext/filePath");
                    // And it says which diff it was made on, as a pull
                    // request with iterations wants: the file's change,
                    // by the number the iteration's changes give it, in
                    // an iteration the pull request has, here its one
                    // against the commit the branches share (the same
                    // iteration on both sides).
                    let diff = |name: &str| {
                        sent.pointer(&format!("/pullRequestThreadContext/{name}"))
                            .and_then(serde_json::Value::as_u64)
                    };
                    if (
                        diff("changeTrackingId"),
                        diff("iterationContext/firstComparingIteration"),
                        diff("iterationContext/secondComparingIteration"),
                    ) != (Some(1), Some(1), Some(1))
                    {
                        return Some(Write::Refused(
                            400,
                            r#"{"$id":"1","message":"The pull request thread context is not valid.","typeKey":"InvalidArgumentValueException","errorCode":0,"eventId":0}"#
                                .to_owned(),
                        ));
                    }
                    let (Ok(right), Ok(left), true) = (right, left, file.starts_with('/')) else {
                        return Some(Write::Refused(
                            400,
                            r#"{"$id":"1","message":"The thread context is not valid.","typeKey":"InvalidArgumentValueException","errorCode":0,"eventId":0}"#
                                .to_owned(),
                        ));
                    };
                    let several = |ends: Option<(u32, u32)>| {
                        ends.filter(|(first, last)| first != last)
                            .map(|(first, _)| first)
                    };
                    Some(Write::LineComment {
                        path: file.trim_start_matches('/').to_owned(),
                        new_line: right.map(|(_, last)| last),
                        old_line: left.map(|(_, last)| last),
                        start: (several(right), several(left)),
                        body: text("/comments/0/content"),
                    })
                } else if post && let Some(to) = number("/pullRequests/1/threads/", "/comments") {
                    Some(Write::Reply {
                        to,
                        body: text("/content"),
                    })
                } else if patched && let Some(thread) = number("/pullRequests/1/threads/", "") {
                    // A status alone: the thread's other fields stay.
                    let status = sent.get("status")?;
                    let resolved = match status.as_str() {
                        Some(status) => {
                            matches!(status, "fixed" | "wontFix" | "closed" | "byDesign")
                        }
                        // By number: 1 is active, 2 fixed.
                        None => status.as_u64().is_some_and(|status| status >= 2),
                    };
                    Some(Write::Resolve { thread, resolved })
                } else {
                    None
                }
            }
        }
    }

    /// What `request`, which isn't a GET, asks this host for.
    fn write(&self, request: &Request) -> Option<Write> {
        use bonsai_providers::Method;
        let path = request.url.split('?').next().unwrap_or_default();
        let sent: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let text = |pointer: &str| {
            sent.pointer(pointer)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned()
        };
        let post = request.method == Method::Post;
        let put = request.method == Method::Put;
        let patched = request.method == Method::Patch;
        let title = sent
            .get("title")
            .and_then(|t| t.as_str())
            .map(str::to_owned);
        let names = |pointer: &str| -> Option<Vec<String>> {
            sent.pointer(pointer).and_then(|v| v.as_array()).map(|all| {
                all.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
        };
        // By the ids the fake's labels and people have.
        let by_id = |pointer: &str, names: [&str; 2], first: u64| -> Option<Vec<String>> {
            sent.pointer(pointer).and_then(|v| v.as_array()).map(|all| {
                all.iter()
                    .filter_map(serde_json::Value::as_u64)
                    .map(|id| names[usize::from(id != first)].to_owned())
                    .collect()
            })
        };
        // Issue 2, written to much as the pull request is.
        let issue = match self.kind {
            ProviderKind::GitHub | ProviderKind::Gitea => {
                if post && path.ends_with("/issues/2/comments") {
                    Some(Write::IssueComment(text("/body")))
                } else if patched && path.ends_with("/issues/2") && text("/state") == "closed" {
                    Some(Write::IssueClose)
                } else if patched && path.ends_with("/issues/2") && text("/state") == "open" {
                    Some(Write::IssueReopen)
                } else {
                    None
                }
            }
            ProviderKind::GitLab => {
                if post && path.ends_with("/issues/2/notes") {
                    Some(Write::IssueComment(text("/body")))
                } else if put && path.ends_with("/issues/2") && text("/state_event") == "close" {
                    Some(Write::IssueClose)
                } else if put && path.ends_with("/issues/2") && text("/state_event") == "reopen" {
                    Some(Write::IssueReopen)
                } else {
                    None
                }
            }
            ProviderKind::Bitbucket | ProviderKind::AzureDevOps => None,
        };
        if issue.is_some() {
            return issue;
        }
        if let Some(thread) = self.thread_write(request, path, &sent) {
            return Some(thread);
        }
        match self.kind {
            ProviderKind::GitHub => {
                if post && path.ends_with("/issues/1/comments") {
                    Some(Write::Comment(text("/body")))
                } else if post && path.ends_with("/pulls/1/reviews") && text("/event") == "APPROVE"
                {
                    Some(Write::Approve(text("/body")))
                } else if post
                    && path.ends_with("/pulls/1/reviews")
                    && text("/event") == "REQUEST_CHANGES"
                {
                    Some(Write::RequestChanges(text("/body")))
                } else if put && path.ends_with("/pulls/1/merge") {
                    Some(Write::Merge)
                } else if patched && path.ends_with("/issues/1") && text("/state") == "closed" {
                    Some(Write::Close)
                } else if patched && path.ends_with("/issues/1") && text("/state") == "open" {
                    Some(Write::Reopen)
                } else if patched && path.ends_with("/issues/1") {
                    Some(Write::Edit {
                        title,
                        labels: names("/labels"),
                        assignees: names("/assignees"),
                    })
                } else {
                    None
                }
            }
            ProviderKind::GitLab => {
                if post && path.ends_with("/merge_requests/1/notes") {
                    Some(Write::Comment(text("/body")))
                } else if post && path.ends_with("/merge_requests/1/approve") {
                    Some(Write::Approve(String::new()))
                } else if put && path.ends_with("/merge_requests/1/merge") {
                    Some(Write::Merge)
                } else if post
                    && path.ends_with("/merge_requests/1/draft_notes/bulk_publish")
                    && text("/reviewer_state") == "requested_changes"
                {
                    Some(Write::RequestChanges(text("/note")))
                } else if put
                    && path.ends_with("/merge_requests/1")
                    && text("/state_event") == "close"
                {
                    Some(Write::Close)
                } else if put
                    && path.ends_with("/merge_requests/1")
                    && text("/state_event") == "reopen"
                {
                    Some(Write::Reopen)
                } else if put && path.ends_with("/merge_requests/1") {
                    Some(Write::Edit {
                        title,
                        // One string, the names between commas.
                        labels: sent.get("labels").and_then(|l| l.as_str()).map(|all| {
                            all.split(',')
                                .filter(|name| !name.is_empty())
                                .map(str::to_owned)
                                .collect()
                        }),
                        assignees: by_id("/assignee_ids", ["ada", "grace"], 1),
                    })
                } else if post && path.ends_with("/merge_trains/merge_requests/1") {
                    Some(Write::Board {
                        later: sent.get("auto_merge") == Some(&serde_json::Value::Bool(true)),
                    })
                } else if post
                    && path.ends_with("/merge_requests/1/cancel_merge_when_pipeline_succeeds")
                {
                    Some(Write::Leave)
                } else {
                    None
                }
            }
            ProviderKind::Bitbucket => {
                if post && path.ends_with("/pullrequests/1/comments") {
                    Some(Write::Comment(text("/content/raw")))
                } else if post && path.ends_with("/pullrequests/1/approve") {
                    Some(Write::Approve(String::new()))
                } else if post && path.ends_with("/pullrequests/1/request-changes") {
                    Some(Write::RequestChanges(String::new()))
                } else if post && path.ends_with("/pullrequests/1/decline") {
                    Some(Write::Close)
                } else if post && path.ends_with("/pullrequests/1/merge") {
                    Some(Write::Merge)
                } else if put && path.ends_with("/pullrequests/1") {
                    Some(Write::Edit {
                        title,
                        labels: None,
                        assignees: None,
                    })
                } else {
                    None
                }
            }
            ProviderKind::Gitea => {
                if post && path.ends_with("/issues/1/comments") {
                    Some(Write::Comment(text("/body")))
                } else if post && path.ends_with("/pulls/1/reviews") && text("/event") == "APPROVED"
                {
                    Some(Write::Approve(text("/body")))
                } else if post
                    && path.ends_with("/pulls/1/reviews")
                    && text("/event") == "REQUEST_CHANGES"
                {
                    Some(Write::RequestChanges(text("/body")))
                } else if patched && path.ends_with("/pulls/1") && text("/state") == "closed" {
                    Some(Write::Close)
                } else if patched && path.ends_with("/pulls/1") && text("/state") == "open" {
                    Some(Write::Reopen)
                } else if post && path.ends_with("/pulls/1/merge") {
                    Some(Write::Merge)
                } else if patched && path.ends_with("/issues/1") {
                    Some(Write::Edit {
                        title,
                        labels: None,
                        assignees: names("/assignees"),
                    })
                } else if put && path.ends_with("/issues/1/labels") {
                    Some(Write::Edit {
                        title: None,
                        labels: by_id("/labels", ["bug", "docs"], 7),
                        assignees: None,
                    })
                } else {
                    None
                }
            }
            ProviderKind::AzureDevOps => {
                if post && path.ends_with("/pullRequests/1/threads") {
                    Some(Write::Comment(text("/comments/0/content")))
                } else if put
                    && path.ends_with("/pullRequests/1/reviewers/d6245f20")
                    && sent["vote"] == 10
                {
                    Some(Write::Approve(String::new()))
                } else if put
                    && path.ends_with("/pullRequests/1/reviewers/d6245f20")
                    && sent["vote"] == -5
                {
                    Some(Write::RequestChanges(String::new()))
                } else if patched
                    && path.ends_with("/pullRequests/1")
                    && text("/status") == "abandoned"
                {
                    Some(Write::Close)
                } else if patched
                    && path.ends_with("/pullRequests/1")
                    && text("/status") == "active"
                {
                    Some(Write::Reopen)
                } else if patched
                    && path.ends_with("/pullRequests/1")
                    && text("/status") == "completed"
                {
                    Some(Write::Merge)
                } else if patched && path.ends_with("/pullRequests/1") && title.is_some() {
                    Some(Write::Edit {
                        title,
                        labels: None,
                        assignees: None,
                    })
                } else {
                    None
                }
            }
        }
    }
}

/// A fake host of one kind, and what it holds.
pub(super) struct Fake {
    pub(super) host: Arc<Host>,
    world: Arc<Mutex<World>>,
}

impl Fake {
    /// A host of `kind` whose repository has pull request 1 open, with
    /// one comment and two checks, one of them failed.
    pub(super) fn new(kind: ProviderKind) -> Self {
        let host = empty(kind);
        let world = Arc::new(Mutex::new(World::new(kind)));
        world.lock().unwrap().publish(&host);
        let written = world.clone();
        host.on_write(move |host, request| {
            let mut world = written.lock().unwrap();
            if world.kind == ProviderKind::GitHub && request.url.ends_with("/graphql") {
                return Some((200, world.graphql(request)));
            }
            let sent: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
            let mut status = 200;
            let answer = match world.write(request)? {
                // While its pipeline runs no way onto the train is open
                // now; asked to board once it passes, GitLab accepts
                // that for later.
                Write::Board { later: false } if world.lint == "pending" => {
                    status = 400;
                    Some(
                        r#"{"message":"400 Bad request - No available merge train strategy"}"#
                            .to_owned(),
                    )
                }
                Write::Board { later } => {
                    if later && world.lint == "pending" {
                        world.mutations.push("board when its pipeline passes");
                        world.queue = Queue::Boarding;
                        status = 202;
                    } else {
                        world.mutations.push("board");
                        world.queue = Queue::At(1);
                        status = 201;
                    }
                    Some("[]".to_owned())
                }
                Write::Leave => {
                    world.mutations.push("leave");
                    world.queue = Queue::Empty;
                    Some(world.pull())
                }
                Write::Refused(code, why) => {
                    status = code;
                    Some(why)
                }
                Write::LineComment {
                    path,
                    new_line,
                    old_line,
                    start,
                    body,
                } => {
                    let id = world.start_thread_in(&path, "ada", new_line, old_line, &body);
                    // The same line twice is a comment on one line.
                    let (new_start, old_start) = start;
                    let made = world.threads.last_mut().expect("just added");
                    made.new_start = new_start.filter(|start| Some(*start) != new_line);
                    made.old_start = old_start.filter(|start| Some(*start) != old_line);
                    let thread = made.clone();
                    Some(match world.kind {
                        ProviderKind::GitLab | ProviderKind::AzureDevOps => world.thread(&thread),
                        // The review made for it; its comments are read
                        // from there.
                        ProviderKind::Gitea => format!(
                            r#"{{"id":{},"user":{{"id":1,"login":"ada","full_name":"Ada"}},"body":"","state":"COMMENT","official":false,"dismissed":false,"comments_count":1,"commit_id":"abc1"}}"#,
                            review_of(id)
                        ),
                        _ => {
                            status = 201;
                            world.line_comment(&thread, id)
                        }
                    })
                }
                Write::Reply { to, body } => {
                    if let Some(thread) = world.thread_of(to).map(|thread| thread.id) {
                        let id = world.reply(thread, "ada", &body);
                        let thread = world.thread_of(id).expect("just added").clone();
                        Some(world.line_comment(&thread, id))
                    } else {
                        status = 404;
                        Some(r#"{"message":"Not Found"}"#.to_owned())
                    }
                }
                Write::Resolve { thread, resolved } => {
                    if let Some(found) = world.thread_mut(thread) {
                        found.resolved = resolved;
                        let found = found.clone();
                        Some(match world.kind {
                            ProviderKind::GitLab | ProviderKind::AzureDevOps => {
                                world.thread(&found)
                            }
                            ProviderKind::Bitbucket if resolved => {
                                r#"{"type":"comment_resolution","user":{"display_name":"Ada","nickname":"ada"},"created_on":"2026-11-13T12:00:00Z"}"#.to_owned()
                            }
                            // Reopened: 204, with nothing in it.
                            _ => {
                                status = 204;
                                String::new()
                            }
                        })
                    } else {
                        status = 404;
                        Some(r#"{"message":"Not Found"}"#.to_owned())
                    }
                }
                Write::Comment(body) => {
                    world.comments.push(("ada", body));
                    Some(world.comment(world.comments.len() - 1))
                }
                Write::Approve(message) => {
                    world.approved = true;
                    if !message.is_empty() {
                        world.review_message = Some(message);
                    }
                    (world.kind == ProviderKind::GitHub)
                        .then(|| r#"{"id":5,"state":"APPROVED"}"#.to_owned())
                }
                Write::RequestChanges(message) => {
                    world.changes_requested = true;
                    world.approved = false;
                    if !message.is_empty() {
                        // GitLab posts a review's summary as a note.
                        if world.kind == ProviderKind::GitLab {
                            world.comments.push(("ada", message));
                        } else {
                            world.review_message = Some(message);
                        }
                    }
                    (world.kind == ProviderKind::GitHub)
                        .then(|| r#"{"id":5,"state":"CHANGES_REQUESTED"}"#.to_owned())
                }
                Write::Edit {
                    title,
                    labels,
                    assignees,
                } => {
                    // GitHub and Gitea call it the body; the others the
                    // description.
                    if let Some(description) = sent
                        .get("body")
                        .or_else(|| sent.get("description"))
                        .and_then(|d| d.as_str())
                    {
                        world.description = description.to_owned();
                    }
                    if let Some(title) = title {
                        world.title = title;
                    }
                    if let Some(labels) = labels {
                        world.labels = labels;
                    }
                    if let Some(assignees) = assignees {
                        world.assignees = assignees;
                    }
                    Some(world.pull())
                }
                Write::IssueComment(body) => {
                    world.issue_comments.push(("ada", body));
                    let comments = world.issue_comments.clone();
                    Some(world.comment_of(&comments, comments.len() - 1))
                }
                Write::IssueClose => {
                    world.issue_state = "closed";
                    world.issue()
                }
                Write::IssueReopen => {
                    world.issue_state = "open";
                    world.issue()
                }
                Write::Close => {
                    world.state = "closed";
                    Some(world.pull())
                }
                Write::Reopen => {
                    world.state = "open";
                    Some(world.pull())
                }
                Write::Merge => {
                    world.state = "merged";
                    world.merged_with = Some(sent);
                    match world.kind {
                        ProviderKind::GitHub => Some(r#"{"merged":true,"sha":"fff"}"#.to_owned()),
                        ProviderKind::Gitea => Some(String::new()),
                        _ => Some(world.pull()),
                    }
                }
            };
            world.publish(host);
            answer.map(|answer| (status, answer))
        });
        Self { host, world }
    }

    /// What the host holds now.
    pub(super) fn world(&self) -> World {
        self.world.lock().unwrap().clone()
    }

    /// Changes what the host holds, as something done elsewhere would.
    pub(super) fn change(&self, change: impl FnOnce(&mut World)) {
        let mut world = self.world.lock().unwrap();
        change(&mut world);
        world.publish(&self.host);
    }
}

/// Has `host` answer with two CI runs: 42, for `feature` at `abc1`, which
/// failed in its `lint` job after `core` passed, and 41, for `main`,
/// which passed.
fn publish_runs(kind: ProviderKind, host: &Host) {
    match kind {
        ProviderKind::GitHub => {
            let run = |id: u64, branch: &str, conclusion: &str| {
                format!(
                    r#"{{"id":{id},"name":"CI","display_title":"Run {id}","head_branch":"{branch}","head_sha":"abc{}","event":"push","status":"completed","conclusion":"{conclusion}","created_at":"2026-12-0{}T09:00:00Z","html_url":"https://github.com/ada/engine/actions/runs/{id}","actor":{{"login":"grace"}}}}"#,
                    id - 41,
                    id - 40
                )
            };
            host.set(
                "/actions/runs?",
                format!(
                    r#"{{"workflow_runs":[{},{}]}}"#,
                    run(42, "feature", "failure"),
                    run(41, "main", "success")
                ),
            );
            host.set(
                "/actions/runs/42/jobs",
                r#"{"jobs":[{"id":21,"name":"core","status":"completed","conclusion":"success","html_url":null},{"id":22,"name":"lint","status":"completed","conclusion":"failure","html_url":null}]}"#
                    .to_owned(),
            );
            host.set(
                "/actions/runs/41/jobs",
                r#"{"jobs":[{"id":19,"name":"core","status":"completed","conclusion":"success","html_url":null}]}"#
                    .to_owned(),
            );
            for artifacts in ["/actions/runs/42/artifacts", "/actions/runs/41/artifacts"] {
                host.set(artifacts, r#"{"total_count":0,"artifacts":[]}"#.to_owned());
            }
            host.set("/actions/workflows?", r#"{"workflows":[]}"#.to_owned());
            host.set(
                "/actions/jobs/22/logs",
                "2026-12-02T09:00:03.0000000Z error: lint failed\n".to_owned(),
            );
        }
        ProviderKind::GitLab => {
            host.set(
                "/pipelines?",
                r#"[{"id":42,"iid":2,"status":"failed","ref":"feature","sha":"abc1","source":"push","created_at":"2026-12-02T09:00:00.000Z","web_url":"https://gitlab.com/ada/engine/-/pipelines/42","user":{"username":"grace"}},
 {"id":41,"iid":1,"status":"success","ref":"main","sha":"abc0","source":"push","created_at":"2026-12-01T09:00:00.000Z","web_url":"https://gitlab.com/ada/engine/-/pipelines/41","user":{"username":"grace"}}]"#
                    .to_owned(),
            );
            host.set(
                "/pipelines/42/jobs",
                r#"[{"id":22,"name":"lint","stage":"test","status":"failed","web_url":"https://gitlab.com/ada/engine/-/jobs/22"},{"id":21,"name":"core","stage":"test","status":"success","web_url":"https://gitlab.com/ada/engine/-/jobs/21"}]"#
                    .to_owned(),
            );
            host.set(
                "/pipelines/41/jobs",
                r#"[{"id":19,"name":"core","stage":"test","status":"success","web_url":"https://gitlab.com/ada/engine/-/jobs/19"}]"#
                    .to_owned(),
            );
            host.set("/jobs/22/trace", "$ lint\nerror: lint failed\n".to_owned());
        }
        ProviderKind::Bitbucket => {
            host.set(
                "/pipelines/",
                r#"{"pagelen":30,"values":[
 {"uuid":"{p-2}","build_number":42,"created_on":"2026-12-02T09:00:00Z","creator":{"display_name":"Grace","nickname":"grace"},"target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"feature","commit":{"type":"commit","hash":"abc1"},"selector":{"type":"default"}},"trigger":{"name":"PUSH"},"state":{"name":"COMPLETED","result":{"name":"FAILED"}}},
 {"uuid":"{p-1}","build_number":41,"created_on":"2026-12-01T09:00:00Z","creator":{"display_name":"Grace","nickname":"grace"},"target":{"type":"pipeline_ref_target","ref_type":"branch","ref_name":"main","commit":{"type":"commit","hash":"abc0"},"selector":{"type":"default"}},"trigger":{"name":"PUSH"},"state":{"name":"COMPLETED","result":{"name":"SUCCESSFUL"}}}]}"#
                    .to_owned(),
            );
            host.set(
                "/pipelines/%7Bp-2%7D/steps/",
                r#"{"values":[{"uuid":"{s-1}","name":"core","state":{"name":"COMPLETED","result":{"name":"SUCCESSFUL"}}},{"uuid":"{s-2}","name":"lint","state":{"name":"COMPLETED","result":{"name":"FAILED"}}}]}"#
                    .to_owned(),
            );
            host.set(
                "/pipelines/%7Bp-1%7D/steps/",
                r#"{"values":[{"uuid":"{s-0}","name":"core","state":{"name":"COMPLETED","result":{"name":"SUCCESSFUL"}}}]}"#
                    .to_owned(),
            );
            host.set(
                "/steps/%7Bs-2%7D/log",
                "+ lint\nerror: lint failed\n".to_owned(),
            );
        }
        ProviderKind::Gitea => {
            let run = |id: u64, branch: &str, conclusion: &str| {
                format!(
                    r#"{{"id":{id},"url":"https://codeberg.org/api/v1/repos/ada/engine/actions/runs/{id}","html_url":"https://codeberg.org/ada/engine/actions/runs/{id}","display_title":"Run {id}","path":"ci.yml@refs/heads/{branch}","event":"push","run_attempt":1,"run_number":{id},"head_sha":"abc{}","head_branch":"{branch}","status":"completed","conclusion":"{conclusion}","actor":{{"id":2,"login":"grace","full_name":"Grace"}},"started_at":"2026-12-0{}T09:00:00Z","completed_at":"2026-12-0{}T09:03:00Z"}}"#,
                    id - 41,
                    id - 40,
                    id - 40
                )
            };
            host.set(
                "/actions/runs?",
                format!(
                    r#"{{"total_count":2,"workflow_runs":[{},{}]}}"#,
                    run(42, "feature", "failure"),
                    run(41, "main", "success")
                ),
            );
            host.set(
                "/actions/runs/42/jobs",
                r#"{"total_count":2,"jobs":[{"id":21,"run_id":42,"name":"core","status":"completed","conclusion":"success","html_url":"https://codeberg.org/ada/engine/actions/runs/42/jobs/0"},{"id":22,"run_id":42,"name":"lint","status":"completed","conclusion":"failure","html_url":"https://codeberg.org/ada/engine/actions/runs/42/jobs/1"}]}"#
                    .to_owned(),
            );
            host.set(
                "/actions/runs/41/jobs",
                r#"{"total_count":1,"jobs":[{"id":19,"run_id":41,"name":"core","status":"completed","conclusion":"success","html_url":"https://codeberg.org/ada/engine/actions/runs/41/jobs/0"}]}"#
                    .to_owned(),
            );
            host.set("/actions/workflows", r#"{"workflows":[]}"#.to_owned());
            host.set(
                "/actions/jobs/22/logs",
                "2026-12-02T09:00:03.0000000Z error: lint failed\n".to_owned(),
            );
        }
        ProviderKind::AzureDevOps => {
            host.set(
                "queryOrder=queueTimeDescending&$top=30",
                r#"{"count":2,"value":[
 {"id":42,"buildNumber":"20261202.1","status":"completed","result":"failed","queueTime":"2026-12-02T09:00:00Z","sourceBranch":"refs/heads/feature","sourceVersion":"abc1","definition":{"id":7,"name":"CI"},"reason":"individualCI","requestedFor":{"displayName":"Grace"}},
 {"id":41,"buildNumber":"20261201.1","status":"completed","result":"succeeded","queueTime":"2026-12-01T09:00:00Z","sourceBranch":"refs/heads/main","sourceVersion":"abc0","definition":{"id":7,"name":"CI"},"reason":"individualCI","requestedFor":{"displayName":"Grace"}}]}"#
                    .to_owned(),
            );
            host.set(
                "/builds/42/timeline",
                r#"{"id":"8f2e","changeId":12,"records":[{"id":"r2","parentId":"s1","type":"Job","name":"lint","state":"completed","result":"failed","order":2,"log":{"id":9}},{"id":"r1","parentId":"s1","type":"Job","name":"core","state":"completed","result":"succeeded","order":1,"log":{"id":5}}]}"#
                    .to_owned(),
            );
            host.set(
                "/builds/41/timeline",
                r#"{"id":"8f2d","changeId":11,"records":[{"id":"r1","parentId":"s1","type":"Job","name":"core","state":"completed","result":"succeeded","order":1,"log":{"id":5}}]}"#
                    .to_owned(),
            );
            host.set(
                "/builds/42/logs/9",
                "2026-12-02T09:01:00Z ##[error]lint failed".to_owned(),
            );
            host.set(
                "/build/definitions?",
                r#"{"count":0,"value":[]}"#.to_owned(),
            );
        }
    }
}
