//! Measures Bonsai on a large repository: 100,000 commits with merges, 10,000
//! tracked files, 10,000 changes in the work tree and a 50,000-line diff.
//!
//! It also measures the hosted screens against a fake host: a pull request
//! of 500 comments, a Files tab of 20,000 diff lines, a list of 1,200 pull
//! requests, a job log of 100,000 lines, a CI run of 100 jobs with 1,000
//! annotations and 300 artifacts, a release of 300 files, and a full inbox
//! (see [`screens`]).
//!
//! Ignored by default because it takes a few minutes. Run it with
//!
//! ```sh
//! cargo test -p bonsai --release --test perf -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Set `BONSAI_PERF_REPO` to a folder to keep the generated repository
//! between runs. Results and budgets are recorded in `docs/performance.md`.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use bonsai::{
    changes::{ChangesView, group_rows, tree_nodes},
    history::{HistoryView, unpushed},
    refs::RefsPanel,
    repository::RepositoryModel,
};
use bonsai_git::{
    DiffOptions, DiffOutput, DiffTarget, Git, LogFilter, LogScope, PatchHunks, RemoteBranch,
    Repository, Tracking,
};
use bonsai_graph::{Commit, Layout};
use gpui_kit::{AppContext as _, ElementId, TestAppContext};

const COMMITS: usize = 100_000;
const FILES: usize = 10_000;
const BIG_LINES: usize = 50_000;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn file(n: usize) -> String {
    format!("src/d{:03}/file{n:05}.txt", n % 100)
}

/// Writes the history with one `git fast-import` stream: a first commit with
/// every file, then commits that each change one file, a merge from a side
/// branch every 25 commits, and a branch and a tag every 500.
fn generate(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Bonsai"),
        ("user.email", "bonsai@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(root, &["config", key, value]);
    }
    let mut stream = String::new();
    let mut time = 1_600_000_000_u64;
    let mut commit = |stream: &mut String, r#ref: &str, mark: usize, message: &str| {
        time += 60;
        let _ = write!(
            stream,
            "commit {}\nmark :{mark}\ncommitter Ada <ada@example.com> {time} +0000\ndata {}\n{message}\n",
            r#ref,
            message.len()
        );
    };
    let inline = |stream: &mut String, path: &str, data: &str| {
        let _ = write!(
            stream,
            "M 100644 inline {path}\ndata {}\n{data}\n",
            data.len()
        );
    };

    commit(&mut stream, "refs/heads/main", 1, "Initial commit");
    for n in 0..FILES {
        inline(&mut stream, &file(n), &format!("file {n}\n"));
    }
    let big: String = (0..BIG_LINES).fold(String::new(), |mut big, n| {
        let _ = writeln!(big, "line {n}");
        big
    });
    inline(&mut stream, "big.txt", &big);
    stream.push('\n');

    let mut main = 1;
    let mut mark = 1;
    for n in 1..COMMITS {
        mark += 1;
        if n % 25 == 0 {
            // A side commit off the last main commit, then a merge of it.
            commit(
                &mut stream,
                "refs/heads/side",
                mark,
                &format!("Side work {n}"),
            );
            let _ = writeln!(stream, "from :{main}");
            inline(&mut stream, &format!("side/{n}.txt"), "side\n");
            stream.push('\n');
            let side = mark;
            mark += 1;
            commit(
                &mut stream,
                "refs/heads/main",
                mark,
                &format!("Merge side work {n}"),
            );
            let _ = writeln!(stream, "from :{main}\nmerge :{side}");
        } else {
            commit(
                &mut stream,
                "refs/heads/main",
                mark,
                &format!("Change file {} (commit {n})", n % FILES),
            );
            let _ = writeln!(stream, "from :{main}");
            inline(
                &mut stream,
                &file(n % FILES),
                &format!("file {} at {n}\n", n % FILES),
            );
        }
        stream.push('\n');
        main = mark;
        if n % 500 == 0 {
            let _ = write!(
                stream,
                "reset refs/heads/feature/{n}\nfrom :{main}\n\nreset refs/tags/v{n}\nfrom :{main}\n\n"
            );
        }
    }
    let mut child = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), stream.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    git(root, &["checkout", "-qf", "main"]);
    git(root, &["commit-graph", "write", "--reachable"]);

    // 10,000 changes: half the tracked files edited, 5,000 new files, and
    // every line of the big file changed.
    for n in (0..FILES).step_by(2) {
        std::fs::write(root.join(file(n)), format!("edited {n}\n")).unwrap();
    }
    for n in 0..5_000 {
        let path = root.join(format!("new/d{:02}/new{n:04}.txt", n % 50));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "new\n").unwrap();
    }
    let edited: String = (0..BIG_LINES).fold(String::new(), |mut big, n| {
        let _ = writeln!(big, "changed line {n}");
        big
    });
    std::fs::write(root.join("big.txt"), edited).unwrap();
    std::fs::write(root.join(".generated"), "").unwrap();
}

fn repository() -> (Option<tempfile::TempDir>, PathBuf) {
    let (temp, root) = if let Some(path) = std::env::var_os("BONSAI_PERF_REPO") {
        (None, PathBuf::from(path))
    } else {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("large");
        (Some(temp), root)
    };
    if !root.join(".generated").exists() {
        let started = Instant::now();
        generate(&root);
        println!("generated the repository in {:.1?}", started.elapsed());
    }
    (temp, root)
}

/// Resident memory of this process, in megabytes (Linux and macOS).
fn resident_mb() -> f64 {
    let pid = std::process::id().to_string();
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<f64>()
        .unwrap_or(0.0)
        / 1024.0
}

struct Report(Vec<(String, Duration, Option<Duration>)>);

impl Report {
    fn time<T>(&mut self, name: &str, budget: Option<u64>, work: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let out = work();
        self.record(name, started.elapsed(), budget);
        out
    }

    fn record(&mut self, name: &str, took: Duration, budget: Option<u64>) {
        let budget = budget.map(Duration::from_millis);
        let verdict = match budget {
            Some(b) if took > b => format!("  MISSES {b:?}"),
            Some(b) => format!("  within {b:?}"),
            None => String::new(),
        };
        println!("{name:<52} {took:>10.1?}{verdict}");
        self.0.push((name.to_owned(), took, budget));
    }
}

/// Arya's budgets (docs/performance.md): 120 fps (8 ms frames), open in
/// 250 ms, refresh 10k changes in 150 ms, under 300 MB with 100k commits.
const FRAME_MS: u64 = 8;
const OPEN_MS: u64 = 250;
const REFRESH_MS: u64 = 150;
const MEMORY_MB: f64 = 300.0;

#[gpui_kit::test]
#[ignore = "takes minutes; run with --ignored --release"]
fn large_repository(cx: &mut TestAppContext) {
    let (_temp, root) = repository();
    let git_binary = Git::locate(None).unwrap();
    let repository = Repository::open(&git_binary, &root).unwrap();
    let mut report = Report(Vec::new());
    cx.update(bonsai::ui::theme::init);
    let memory_before = resident_mb();

    // The app: open the repository, refresh, page through all of history.
    let started = Instant::now();
    let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
    cx.run_until_parked();
    report.record("open: first snapshot", started.elapsed(), None);
    let step = Instant::now();
    let changes = cx.new(|cx| ChangesView::new(model.clone(), cx));
    cx.run_until_parked();
    report.record("open: changes view", step.elapsed(), None);
    report.record("open in total", started.elapsed(), Some(OPEN_MS));
    let step = Instant::now();
    let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
    let history = cx.new(|cx| HistoryView::new(model.clone(), refs, cx));
    history.update(cx, HistoryView::start);
    cx.run_until_parked();
    report.record("show History: first page", step.elapsed(), Some(OPEN_MS));
    changes.read_with(cx, |view, _| assert!(view.rows().len() > 10_000));

    let started = Instant::now();
    model.update(cx, RepositoryModel::refresh);
    cx.run_until_parked();
    report.record(
        "refresh with 10k changes",
        started.elapsed(),
        Some(REFRESH_MS),
    );

    // Select every change (⌘A), then read the selection as a render and
    // the context menu do.
    changes.update(cx, |view, _| {
        let all: Vec<_> = view
            .rows()
            .iter()
            .filter(|row| row.change.is_some())
            .map(|row| ElementId::Name(row.id.clone()))
            .collect();
        view.list().set_selected(all);
    });
    let selected = report.time(
        "read a selection of all 10k changes",
        Some(FRAME_MS),
        || {
            changes.read_with(cx, |view, _| {
                let t = view.selection();
                t.staged.len() + t.unstaged.len() + t.untracked.len() + t.conflicted.len()
            })
        },
    );
    assert!(selected >= 10_000);

    let started = Instant::now();
    let mut slowest = Duration::ZERO;
    let mut pages = 0;
    while !history.read_with(cx, |view, _| view.is_exhausted()) {
        let page = Instant::now();
        history.update(cx, HistoryView::load_more);
        cx.run_until_parked();
        slowest = slowest.max(page.elapsed());
        pages += 1;
    }
    let loaded = history.read_with(cx, |view, _| view.commits().len());
    report.record(
        &format!("page through all {loaded} commits ({pages} pages)"),
        started.elapsed(),
        None,
    );
    report.record("slowest page, read and shown", slowest, None);

    // How much of a page is Git, read on a background thread: the rest is
    // the window's own work, which must fit in a frame.
    let mut reader = repository
        .log_reader(&LogScope::All, &LogFilter::default())
        .unwrap();
    let mut slowest_read = Duration::ZERO;
    let mut first = true;
    while !reader.is_done() {
        let read = Instant::now();
        reader.next_page(500).unwrap();
        if !first {
            slowest_read = slowest_read.max(read.elapsed());
        }
        first = false;
    }
    report.record("slowest later page read by Git", slowest_read, None);
    report.record(
        "slowest page's work on the main thread (about)",
        slowest.saturating_sub(slowest_read),
        Some(FRAME_MS),
    );

    let started = Instant::now();
    history.update(cx, |view, cx| {
        let deep = view.commits()[loaded / 2].oid.clone();
        view.reveal(&deep, cx);
    });
    cx.run_until_parked();
    report.record("show a commit 50,000 deep", started.elapsed(), None);
    let started = Instant::now();
    history.update(cx, HistoryView::reload);
    cx.run_until_parked();
    report.record(
        "reload after refs move, keeping it selected",
        started.elapsed(),
        None,
    );
    history.read_with(cx, |view, _| assert!(view.selected().is_some()));

    // The ↑ marks on unpushed commits, worked out again for each page:
    // main one commit ahead of an upstream, with all history loaded.
    let tracked = model.read_with(cx, |model, _| {
        let mut snapshot = model.snapshot().unwrap().clone();
        let head = history.read_with(cx, |view, _| view.commits()[1].oid.clone());
        let branch = snapshot.branches.iter_mut().find(|b| b.is_head).unwrap();
        branch.upstream = Some(Tracking {
            name: "origin/main".into(),
            gone: false,
            ahead: 1,
            behind: 0,
        });
        snapshot.remote_branches.push(RemoteBranch {
            remote: "origin".into(),
            name: "main".into(),
            oid: head,
        });
        snapshot
    });
    let found = history.read_with(cx, |view, _| {
        report.time(
            "find unpushed commits in all history",
            Some(FRAME_MS),
            || unpushed(&tracked, view.commits()).len(),
        )
    });
    assert_eq!(found, 1);

    let memory = resident_mb();
    println!(
        "{:<52} {memory:>8.0} MB (was {memory_before:.0} MB){}",
        "memory with all history loaded",
        if memory > MEMORY_MB {
            "  MISSES"
        } else {
            "  within"
        }
    );

    // The Git side, on its own.
    let snapshot = report.time("snapshot (status of 10k changes)", None, || {
        repository.snapshot().unwrap()
    });
    let rows = report.time("group the changes into rows", None, || {
        group_rows(&snapshot.changes)
    });
    report.time("build the changes tree", None, || tree_nodes(&rows));
    report.time("first history page (500)", None, || {
        repository.log(&LogScope::All, 0, 500).unwrap()
    });
    let all = report.time("whole history in one read", None, || {
        repository.log(&LogScope::All, 0, COMMITS * 2).unwrap()
    });
    report.time("lay out the whole graph", None, || {
        let commits: Vec<Commit<_>> = all
            .iter()
            .map(|c| Commit {
                id: c.oid.clone(),
                parents: c.parents.clone(),
            })
            .collect();
        Layout::new().extend(&commits).len()
    });
    report.time("search messages across history", None, || {
        let filter = LogFilter {
            message: Some("commit 99999".to_owned()),
            ..LogFilter::default()
        };
        repository
            .log_filtered(&LogScope::All, &filter, 0, 500)
            .unwrap()
    });
    report.time("diff of the 50,000-line file", None, || {
        repository
            .diff(
                &DiffTarget::Unstaged(vec!["big.txt".into()]),
                DiffOptions::default(),
            )
            .unwrap()
    });
    let all_changes = report.time("diff of every edited file", None, || {
        let options = DiffOptions {
            max_bytes: None,
            ..DiffOptions::default()
        };
        match repository
            .diff(&DiffTarget::Unstaged(Vec::new()), options)
            .unwrap()
        {
            DiffOutput::Patch(patch) => patch,
            DiffOutput::TooLarge { .. } => unreachable!("no size limit"),
        }
    });
    let paths: Vec<String> = all_changes
        .lines()
        .filter_map(|line| line.strip_prefix("+++ b/"))
        .map(str::to_owned)
        .collect();
    report.time(
        &format!("hunks of every file of that diff ({})", paths.len()),
        None,
        || {
            let hunks = PatchHunks::new(&all_changes);
            paths
                .iter()
                .map(|path| hunks.file(path).len())
                .sum::<usize>()
        },
    );

    let misses: Vec<_> = report
        .0
        .iter()
        .filter(|(_, took, budget)| budget.is_some_and(|b| *took > b))
        .map(|(name, _, _)| name.as_str())
        .collect();
    println!("misses: {misses:?}");
}

// ---------------------------------------------------------------------
// The hosted screens: a long conversation, a large Files tab, a long
// list, and a 100,000-line job log.
// ---------------------------------------------------------------------

// Named to run after `large_repository` (tests run in name order), whose
// memory figure is of this process.
mod screens {
    use std::{
        fmt::Write as _,
        sync::Arc,
        time::{Duration, Instant},
    };

    use bonsai::{
        accounts::{Accounts, Connected, SignInMethod, accounts_path},
        hosted::{Conversation, DetailSection, Files, HostedEnv, HostedKind, HostedView},
        inbox_view::InboxView,
        job_log::JobLog,
        log_viewer::LogViewer,
        releases_view::ReleasesView,
        repository::RepositoryModel,
        runs_view::RunsView,
    };
    use bonsai_git::{Git, Repository};
    use bonsai_keychain::{MemoryStore, Secret, TokenStore};
    use bonsai_providers::{Account, BoxFuture, HttpClient, ProviderKind, Request, Response};
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, VisualTestContext, Window, div, point, px, size,
    };

    use super::{FRAME_MS, OPEN_MS, Report, git};

    /// Comments in the long conversation, with [`EVENTS`] events among
    /// them.
    const COMMENTS: usize = 500;
    const EVENTS: usize = 100;
    /// Files in the large pull request, each with [`FILE_LINES`] changed
    /// lines: 20,000 lines of diff.
    const DIFF_FILES: usize = 50;
    const FILE_LINES: usize = 400;
    /// Pull requests a page of the list holds, and the pages it has.
    const PAGE: usize = 100;
    const PAGES: usize = 12;
    const LOG_LINES: usize = 100_000;

    /// The pull request with the long conversation, and the one with the
    /// large diff; the first page lists them first.
    const TALKED: usize = PAGE * PAGES;
    const LARGE: usize = TALKED - 1;
    /// The pull request of one file with [`LONG_LINES`] lines of diff,
    /// and [`LONG_COMMENTS`] line comments down it.
    const LONG: usize = TALKED - 2;
    const LONG_LINES: usize = 20_000;
    const LONG_COMMENTS: usize = 200;

    fn pull(number: usize) -> String {
        format!(
            r#"{{"number":{number},"title":"Pull {number}: make the sync engine a little faster","body":"About **feature-{number}**.\n\n- one\n- two\n\nSee #12.","user":{{"login":"grace"}},"state":"open","draft":false,"merged_at":null,"head":{{"ref":"feature-{number}","sha":"abc{number}","repo":{{"full_name":"ada/engine"}}}},"base":{{"ref":"main","repo":{{"full_name":"ada/engine"}}}},"labels":[{{"name":"ui","color":"a2eeef"}}],"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/pull/{number}"}}"#
        )
    }

    fn comments() -> String {
        let mut out = String::from("[");
        for n in 0..COMMENTS {
            if n > 0 {
                out.push(',');
            }
            let body = format!(
                "Comment **{n}** on the change, with a [link](https://example.com/{n}) and `code`.\\n\\n- first point about #{n}\\n- second point\\n\\n```rust\\nfn work_{n}() -> usize {{\\n    {n}\\n}}\\n```\\n\\nA closing paragraph that runs on for a while so that it wraps over a few lines in the pane."
            );
            let _ = write!(
                out,
                r#"{{"id":{n},"user":{{"login":"user{}"}},"body":"{body}","created_at":"2026-11-{:02}T{:02}:{:02}:00Z","html_url":"https://github.com/ada/engine/pull/1#issuecomment-{n}"}}"#,
                n % 7,
                10 + n / 144,
                (n % 144) / 6,
                (n % 6) * 10,
            );
        }
        out.push(']');
        out
    }

    fn events() -> String {
        let mut out = String::from("[");
        for n in 0..EVENTS {
            if n > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                r#"{{"event":"labeled","actor":{{"login":"ada"}},"created_at":"2026-11-{:02}T{:02}:05:00Z","label":{{"name":"ui-{n}"}}}}"#,
                10 + n / 24,
                n % 24,
            );
        }
        out.push(']');
        out
    }

    /// A file's diff of `lines` lines, in hunks of 40: 10 of context, 15
    /// removed, 15 added. Hunk `h` starts at line `1 + 25 * h`.
    fn patch(file: usize, lines: usize) -> String {
        let mut patch = String::new();
        let mut line = 1;
        for hunk in 0..lines / 40 {
            let _ = write!(patch, "@@ -{line},25 +{line},25 @@ fn hunk_{hunk}()\\n");
            for n in 0..10 {
                let _ = write!(
                    patch,
                    "     let context_{n} = keep(file_{file}, {line});\\n"
                );
                line += 1;
            }
            for n in 0..15 {
                let _ = write!(patch, "-    let old_{n} = before(file_{file}, {hunk});\\n");
            }
            for n in 0..14 {
                let _ = write!(patch, "+    let new_{n} = after(file_{file}, {hunk});\\n");
            }
            let _ = write!(patch, "+    done();");
            if hunk + 1 < lines / 40 {
                patch.push_str("\\n");
            }
            line += 15;
        }
        patch
    }

    fn file(file: usize, lines: usize) -> String {
        format!(
            r#"{{"sha":"f{file}","filename":"src/module_{file}/engine.rs","status":"modified","additions":{},"deletions":{},"patch":"{}"}}"#,
            lines / 40 * 15,
            lines / 40 * 15,
            patch(file, lines),
        )
    }

    fn files() -> String {
        let files: Vec<String> = (0..DIFF_FILES).map(|n| file(n, FILE_LINES)).collect();
        format!("[{}]", files.join(","))
    }

    /// Line comments down the long file, on a kept line of every other
    /// hunk or so.
    fn line_comments() -> String {
        let hunks = LONG_LINES / 40;
        let comments: Vec<String> = (0..LONG_COMMENTS)
            .map(|n| {
                let line = 1 + 25 * (n * hunks / LONG_COMMENTS) + 3;
                format!(
                    r#"{{"id":{n},"path":"src/module_0/engine.rs","line":{line},"side":"RIGHT","user":{{"login":"user{}"}},"body":"Why **{n}**? See `keep`.","created_at":"2026-11-12T09:00:00Z"}}"#,
                    n % 7
                )
            })
            .collect();
        format!("[{}]", comments.join(","))
    }

    /// GitHub, with a list of [`PAGES`] pages.
    struct Host {
        comments: String,
        events: String,
        files: String,
        long_file: String,
        line_comments: String,
    }

    impl HttpClient for Host {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            let url = request.url.clone();
            let path = url.split('?').next().unwrap_or_default().to_owned();
            let mut headers = Vec::new();
            let body = if path.ends_with("/repos/ada/engine/pulls") {
                let page = url
                    .split("&page=")
                    .nth(1)
                    .and_then(|p| p.parse::<usize>().ok())
                    .unwrap_or(1);
                if page < PAGES {
                    let base = url.split("&page=").next().unwrap_or_default();
                    headers.push((
                        "Link".to_owned(),
                        format!("<{base}&page={}>; rel=\"next\"", page + 1),
                    ));
                }
                let first = TALKED - (page - 1) * PAGE;
                let pulls: Vec<String> = (0..PAGE).map(|n| pull(first - n)).collect();
                format!("[{}]", pulls.join(","))
            } else if path.ends_with(&format!("/issues/{TALKED}/comments")) {
                self.comments.clone()
            } else if path.ends_with(&format!("/issues/{TALKED}/events")) {
                self.events.clone()
            } else if path.ends_with(&format!("/pulls/{LARGE}/files")) {
                self.files.clone()
            } else if path.ends_with(&format!("/pulls/{LONG}/files")) {
                self.long_file.clone()
            } else if path.ends_with(&format!("/pulls/{LONG}/comments")) {
                self.line_comments.clone()
            } else if path.ends_with("/check-runs") {
                r#"{"total_count":0,"check_runs":[]}"#.to_owned()
            } else if path.ends_with("/requested_reviewers") {
                r#"{"users":[],"teams":[]}"#.to_owned()
            } else if path.ends_with("/repos/ada/engine") {
                r#"{"delete_branch_on_merge":false}"#.to_owned()
            } else if path.ends_with("/graphql") {
                r#"{"data":{}}"#.to_owned()
            } else if let Some(number) = path
                .rsplit_once("/pulls/")
                .and_then(|(_, n)| n.parse::<usize>().ok())
            {
                pull(number)
            } else if request.method == bonsai_providers::Method::Get {
                "[]".to_owned()
            } else {
                "{}".to_owned()
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers,
                    body: body.into_bytes(),
                })
            })
        }
    }

    /// The window: the list beside the selected item, as the workspace
    /// lays them out.
    struct Screen {
        hosted: Entity<HostedView>,
    }

    impl Render for Screen {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(div().w(px(360.)).h_full().child(self.hosted.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(HostedView::render_detail(&self.hosted, window, cx)),
                )
        }
    }

    /// Runs what was started, drawing in between: a view reads more as it
    /// renders.
    fn settle(cx: &mut VisualTestContext) {
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        cx.run_until_parked();
    }

    /// Scrolls the wheel over `at` and draws the window, `frames` times:
    /// the slowest and the median frame.
    fn scroll_frames(
        cx: &mut VisualTestContext,
        at: gpui_kit::Point<gpui_kit::Pixels>,
        frames: usize,
    ) -> (Duration, Duration) {
        // One to warm up: fonts, and state the first frame builds.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let mut times = Vec::new();
        for _ in 0..frames {
            cx.simulate_event(gpui_kit::ScrollEvent {
                position: at,
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-90.))),
                ..Default::default()
            });
            let started = Instant::now();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            times.push(started.elapsed());
        }
        times.sort();
        (times[times.len() - 1], times[times.len() / 2])
    }

    fn frames(report: &mut Report, name: &str, (slowest, median): (Duration, Duration)) {
        report.record(&format!("{name}: median frame"), median, Some(FRAME_MS));
        report.record(&format!("{name}: slowest frame"), slowest, None);
    }

    fn job_log() -> String {
        let mut text = String::new();
        for n in 0..LOG_LINES {
            if n % 5_000 == 0 {
                if n > 0 {
                    text.push_str("2026-12-09T10:00:00.0000000Z ##[endgroup]\n");
                }
                let _ = writeln!(
                    text,
                    "2026-12-09T10:00:00.0000000Z ##[group]Step {}",
                    n / 5_000
                );
            } else if n % 9_973 == 0 {
                let _ = writeln!(text, "2026-12-09T10:00:00.0000000Z error: test {n} failed");
            } else {
                let _ = writeln!(
                    text,
                    "2026-12-09T10:00:00.0000000Z \u{1b}[32m   Compiling\u{1b}[0m crate-{n} v0.{}.{} (/home/runner/work/engine/crates/crate-{n})",
                    n % 10,
                    n % 7
                );
            }
        }
        text
    }

    /// A repository cloned from GitHub's `ada/engine`, with an account
    /// for it, whose requests `client` answers.
    fn open(
        cx: &mut TestAppContext,
        client: Arc<dyn HttpClient>,
    ) -> (tempfile::TempDir, HostedEnv, Entity<RepositoryModel>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        let git_binary = Git::locate(None).unwrap();
        Repository::init(&git_binary, &local, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(&local, &["config", key, value]);
        }
        std::fs::write(local.join("a.txt"), "a\n").unwrap();
        git(&local, &["add", "--all"]);
        git(&local, &["commit", "-q", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        Accounts::load(accounts_path(&root), store.clone())
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let env = HostedEnv {
            accounts_path: accounts_path(&root),
            store,
            client,
        };
        cx.update(bonsai::ui::theme::init);
        let repository = Repository::open(&git_binary, &local).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        cx.run_until_parked();
        (dir, env, model)
    }

    #[gpui_kit::test]
    #[ignore = "run with --ignored --release"]
    fn large_hosted_screens(cx: &mut TestAppContext) {
        let (_dir, env, model) = open(
            cx,
            Arc::new(Host {
                comments: comments(),
                events: events(),
                files: files(),
                long_file: format!("[{}]", file(0, LONG_LINES)),
                line_comments: line_comments(),
            }),
        );
        let mut report = Report(Vec::new());
        let hosted = cx.new(|cx| HostedView::new(HostedKind::PullRequests, model.clone(), env, cx));
        let (_screen, cx) = cx.add_window_view({
            let hosted = hosted.clone();
            |_, _| Screen { hosted }
        });
        cx.simulate_resize(size(px(1400.), px(900.)));
        let in_list = point(px(180.), px(600.));
        let in_detail = point(px(900.), px(600.));

        // The list, then the pull request with the long conversation,
        // which it opens on.
        let started = Instant::now();
        hosted.update(cx, HostedView::activate);
        settle(cx);
        report.record(
            &format!("open a pull request of {COMMENTS} comments, {EVENTS} events"),
            started.elapsed(),
            Some(OPEN_MS),
        );
        hosted.read_with(cx, |view, _| {
            assert_eq!(view.selected_number(), Some(TALKED as u64));
            let Some(Conversation::Loaded(comments)) = view.conversation(TALKED as u64) else {
                panic!("the conversation is read");
            };
            assert_eq!(comments.len(), COMMENTS);
            assert_eq!(view.events(TALKED as u64).len(), EVENTS);
        });
        let scrolled = scroll_frames(cx, in_detail, 40);
        frames(&mut report, "scroll that conversation", scrolled);
        // The frames were of a pane that moved, and showed every row.
        let (top, rows) = hosted.read_with(cx, |view, _| view.detail_scroll());
        assert!(top > 2, "scrolled to row {top}");
        assert_eq!(rows, 1 + COMMENTS + EVENTS + 1);

        // Its neighbour's Files tab: 20,000 lines of diff.
        let started = Instant::now();
        hosted.update(cx, |view, cx| {
            view.select(LARGE as u64, cx);
            view.show_section(DetailSection::Files, cx);
        });
        settle(cx);
        report.record(
            &format!("open Files with {} lines of diff", DIFF_FILES * FILE_LINES),
            started.elapsed(),
            Some(OPEN_MS),
        );
        hosted.read_with(cx, |view, _| {
            let Some(Files::Loaded(files)) = view.files(LARGE as u64) else {
                panic!("the files are read");
            };
            assert_eq!(files.len(), DIFF_FILES);
        });
        let scrolled = scroll_frames(cx, in_detail, 40);
        frames(&mut report, "scroll those files", scrolled);
        let (top, rows) = hosted.read_with(cx, |view, _| view.detail_scroll());
        assert!(top > 2, "scrolled to row {top}");
        assert!(rows > DIFF_FILES, "{rows} rows");

        // One file of 20,000 lines of diff, with comments down it: every
        // line shows, and a frame reads only the rows on screen.
        let started = Instant::now();
        hosted.update(cx, |view, cx| view.select(LONG as u64, cx));
        settle(cx);
        report.record(
            &format!("open Files with one file of {LONG_LINES} lines of diff"),
            started.elapsed(),
            Some(OPEN_MS),
        );
        hosted.read_with(cx, |view, _| {
            let Some(Files::Loaded(files)) = view.files(LONG as u64) else {
                panic!("the long file is read");
            };
            assert_eq!(files.len(), 1);
            assert_eq!(view.line_comments(LONG as u64).len(), LONG_COMMENTS);
        });
        let (_, rows) = hosted.read_with(cx, |view, _| view.detail_scroll());
        assert!(rows >= LONG_LINES / 40, "{rows} rows");
        let scrolled = scroll_frames(cx, in_detail, 40);
        frames(&mut report, "scroll that file, at its top", scrolled);
        // Far down it: what a frame costs mustn't grow with the lines
        // above the ones on screen.
        // The wheel moves the pane over the rows laid out so far, so it
        // takes many turns to get there.
        for _ in 0..2_000 {
            if hosted.read_with(cx, |view, _| view.detail_scroll().0) > rows * 3 / 5 {
                break;
            }
            cx.simulate_event(gpui_kit::ScrollEvent {
                position: in_detail,
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-4_000.))),
                ..Default::default()
            });
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
        let scrolled = scroll_frames(cx, in_detail, 40);
        frames(&mut report, "scroll that file, far down it", scrolled);
        let (top, _) = hosted.read_with(cx, |view, _| view.detail_scroll());
        assert!(top > rows / 2, "scrolled to row {top} of {rows}");
        hosted.update(cx, |view, cx| {
            view.show_section(DetailSection::Conversation, cx);
        });
        settle(cx);

        // Every page of the list.
        let mut slowest = Duration::ZERO;
        let started = Instant::now();
        while hosted.read_with(cx, |view, _| view.items().len()) < PAGE * PAGES {
            let page = Instant::now();
            hosted.update(cx, HostedView::load_more);
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            slowest = slowest.max(page.elapsed());
        }
        report.record(
            &format!("page through {} pull requests", PAGE * PAGES),
            started.elapsed(),
            None,
        );
        report.record("slowest page, read and drawn", slowest, None);
        let scrolled = scroll_frames(cx, in_list, 40);
        frames(&mut report, "scroll that list", scrolled);
        let (top, rows) = hosted.read_with(cx, |view, _| view.list_scroll());
        assert!(top > 2, "scrolled to row {top}");
        assert_eq!(rows, PAGE * PAGES);

        // A job's log.
        let text = job_log();
        let log = Arc::new(report.time(
            &format!("parse a log of {LOG_LINES} lines"),
            Some(OPEN_MS),
            || JobLog::parse(&text),
        ));
        assert!(log.len() >= LOG_LINES - LOG_LINES / 5_000 - 1);
        let started = Instant::now();
        let (viewer, cx) = cx.add_window_view({
            let log = log.clone();
            |_, cx| LogViewer::new(log, "job.log".to_owned(), cx)
        });
        cx.simulate_resize(size(px(1400.), px(900.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        report.record("show that log", started.elapsed(), Some(OPEN_MS));
        let scrolled = scroll_frames(cx, point(px(700.), px(500.)), 40);
        frames(&mut report, "scroll that log", scrolled);
        report.time("unfold every group of that log", Some(FRAME_MS), || {
            viewer.update(cx, |viewer, cx| viewer.set_all_open(true, cx));
        });
        viewer.read_with(cx, |viewer, _| assert_eq!(viewer.rows().len(), log.len()));
        let scrolled = scroll_frames(cx, point(px(700.), px(500.)), 40);
        frames(&mut report, "scroll it unfolded", scrolled);
        report.time("find a word in that log", None, || log.find("crate-99999"));

        let misses: Vec<_> = report
            .0
            .iter()
            .filter(|(_, took, budget)| budget.is_some_and(|b| *took > b))
            .map(|(name, _, _)| name.as_str())
            .collect();
        println!("misses: {misses:?}");
    }

    // -----------------------------------------------------------------
    // CI Runs, Releases and the Inbox: a failed run of a 100-job matrix
    // with 1,000 annotations and 300 artifacts, a release of 300 files
    // and 600 lines of notes, and a full inbox.
    // -----------------------------------------------------------------

    const JOBS: usize = 100;
    /// Every fifth job failed; each has [`JOB_ANNOTATIONS`] annotations.
    const JOB_ANNOTATIONS: usize = 50;
    const ARTIFACTS: usize = 300;
    const RELEASES: usize = 30;
    const ASSETS: usize = 300;
    const NOTE_LINES: usize = 600;
    const NOTIFICATIONS: usize = 50;

    fn list(count: usize, item: impl Fn(usize) -> String) -> String {
        let items: Vec<String> = (0..count).map(item).collect();
        format!("[{}]", items.join(","))
    }

    /// GitHub, with one large run, one large release and a full inbox.
    struct Others;

    impl HttpClient for Others {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            let url = request.url.clone();
            let path = url.split('?').next().unwrap_or_default();
            let body = if path.ends_with("/actions/runs") {
                let runs = list(30, |n| {
                    let id = 30 - n;
                    let conclusion = if n == 0 { "failure" } else { "success" };
                    format!(
                        r#"{{"id":{id},"name":"CI","display_title":"Run {id}: make the sync engine a little faster","head_branch":"main","head_sha":"abc{id}","event":"push","status":"completed","conclusion":"{conclusion}","created_at":"2026-12-01T09:00:00Z","html_url":"https://github.com/ada/engine/actions/runs/{id}","actor":{{"login":"grace"}}}}"#
                    )
                });
                format!(r#"{{"workflow_runs":{runs}}}"#)
            } else if path.ends_with("/actions/runs/30/jobs") {
                let jobs = list(JOBS, |n| {
                    let conclusion = if n % 5 == 0 { "failure" } else { "success" };
                    format!(
                        r#"{{"id":{},"name":"test (os-{n}, rust-1.{n})","status":"completed","conclusion":"{conclusion}","html_url":"https://github.com/ada/engine/actions/runs/30/job/{n}"}}"#,
                        1000 + n
                    )
                });
                format!(r#"{{"jobs":{jobs}}}"#)
            } else if path.ends_with("/annotations") {
                list(JOB_ANNOTATIONS, |n| {
                    format!(
                        r#"{{"path":"src/module_{n}/engine.rs","start_line":{},"end_line":{},"annotation_level":"failure","title":"","message":"mismatched types: expected `usize`, found `u64` in the call to work_{n}, which the sync engine makes on every pass"}}"#,
                        n + 1,
                        n + 1
                    )
                })
            } else if path.ends_with("/actions/runs/30/artifacts") {
                let artifacts = list(ARTIFACTS, |n| {
                    format!(
                        r#"{{"id":{n},"name":"test-results-os-{n}","size_in_bytes":{},"expired":false,"expires_at":"2027-03-01T09:00:00Z"}}"#,
                        2048 * (n + 1)
                    )
                });
                format!(r#"{{"total_count":{ARTIFACTS},"artifacts":{artifacts}}}"#)
            } else if path.ends_with("/artifacts") {
                r#"{"total_count":0,"artifacts":[]}"#.to_owned()
            } else if path.ends_with("/jobs") {
                r#"{"jobs":[]}"#.to_owned()
            } else if path.ends_with("/logs") {
                "2026-12-01T09:00:03.0000000Z error: 1 test failed\n".to_owned()
            } else if path.ends_with("/actions/workflows") {
                r#"{"workflows":[]}"#.to_owned()
            } else if path.ends_with("/releases") {
                list(RELEASES, |n| {
                    let (assets, notes) = if n == 0 {
                        let assets = list(ASSETS, |a| {
                            format!(
                                r#"{{"name":"engine-1.{a}-x86_64-unknown-linux-gnu.tar.gz","browser_download_url":"https://github.com/ada/engine/releases/download/v1/{a}.tar.gz","size":{},"download_count":{a}}}"#,
                                4096 * (a + 1)
                            )
                        });
                        let mut notes = String::from("## What's changed\\n\\n");
                        for line in 0..NOTE_LINES {
                            let _ = write!(
                                notes,
                                "- Make part {line} of the sync engine **faster** by @user{} in #{line}\\n",
                                line % 7
                            );
                        }
                        (assets, notes)
                    } else {
                        ("[]".to_owned(), "Fixes.".to_owned())
                    };
                    format!(
                        r#"{{"id":{},"tag_name":"v1.{}.0","name":"Engine 1.{}","body":"{notes}","draft":false,"prerelease":false,"published_at":"2026-12-01T10:00:00Z","author":{{"login":"ada"}},"html_url":"https://github.com/ada/engine/releases/tag/v1.{}.0","assets":{assets}}}"#,
                        RELEASES - n,
                        RELEASES - n,
                        RELEASES - n,
                        RELEASES - n,
                    )
                })
            } else if path.ends_with("/notifications") {
                list(NOTIFICATIONS, |n| {
                    format!(
                        r#"{{"id":"{n}","reason":"review_requested","updated_at":"2026-12-02T09:00:00Z","subject":{{"title":"Pull {n}: make the sync engine a little faster","url":"https://api.github.com/repos/ada/engine/pulls/{n}","type":"PullRequest"}}}}"#
                    )
                })
            } else if request.method == bonsai_providers::Method::Get {
                "[]".to_owned()
            } else {
                "{}".to_owned()
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            })
        }
    }

    /// A list beside what's selected in it, as the workspace lays them
    /// out.
    struct Beside {
        list: gpui_kit::AnyView,
        detail: Box<dyn Fn(&mut gpui_kit::App) -> gpui_kit::AnyElement>,
    }

    impl Render for Beside {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(div().w(px(360.)).h_full().child(self.list.clone()))
                .child(div().flex_1().min_w_0().h_full().child((self.detail)(cx)))
        }
    }

    #[gpui_kit::test]
    #[ignore = "run with --ignored --release"]
    fn large_other_screens(cx: &mut TestAppContext) {
        let (_dir, env, model) = open(cx, Arc::new(Others));
        let mut report = Report(Vec::new());
        let in_list = point(px(180.), px(600.));
        let in_detail = point(px(900.), px(300.));

        // CI Runs, which opens on the failed run.
        let runs = cx.new(|_| RunsView::new(model.clone(), env.clone()));
        let (_screen, window) = cx.add_window_view({
            let (list, view) = (runs.clone(), runs.clone());
            move |_, _| Beside {
                list: list.into(),
                detail: Box::new(move |cx| RunsView::render_detail(&view, cx)),
            }
        });
        window.simulate_resize(size(px(1400.), px(900.)));
        let started = Instant::now();
        runs.update(window, RunsView::activate);
        settle(window);
        report.record(
            &format!(
                "open a run of {JOBS} jobs, {} annotations, {ARTIFACTS} artifacts",
                JOBS / 5 * JOB_ANNOTATIONS
            ),
            started.elapsed(),
            Some(OPEN_MS),
        );
        runs.read_with(window, |view, _| {
            assert_eq!(view.runs().len(), 30);
            assert_eq!(view.jobs().map(<[_]>::len), Some(JOBS));
            assert_eq!(view.annotations().len(), JOBS / 5 * JOB_ANNOTATIONS);
            assert_eq!(view.artifacts().map(<[_]>::len), Some(ARTIFACTS));
            assert!(view.open_log().is_some());
        });
        let scrolled = scroll_frames(window, in_detail, 40);
        frames(&mut report, "scroll that run", scrolled);
        // The frames were of a pane that moved, and showed every row: the
        // top, the jobs, their annotations, and the artifacts under their
        // heading.
        let (top, rows) = runs.read_with(window, |view, _| view.detail_scroll());
        assert!(top > 2, "scrolled to row {top}");
        assert_eq!(rows, 1 + JOBS + JOBS / 5 * JOB_ANNOTATIONS + 1 + ARTIFACTS);
        let scrolled = scroll_frames(window, in_list, 40);
        frames(&mut report, "scroll the runs", scrolled);

        // Releases, which opens on the large one.
        let releases = cx.new(|_| ReleasesView::new(model.clone(), env.clone()));
        let (_screen, window) = cx.add_window_view({
            let (list, view) = (releases.clone(), releases.clone());
            move |_, _| Beside {
                list: list.into(),
                detail: Box::new(move |cx| ReleasesView::render_detail(&view, cx)),
            }
        });
        window.simulate_resize(size(px(1400.), px(900.)));
        let started = Instant::now();
        releases.update(window, ReleasesView::load);
        settle(window);
        report.record(
            &format!("open a release of {ASSETS} files, {NOTE_LINES} lines of notes"),
            started.elapsed(),
            Some(OPEN_MS),
        );
        releases.read_with(window, |view, _| {
            assert_eq!(view.releases().len(), RELEASES);
            assert_eq!(view.selected().unwrap().assets.len(), ASSETS);
        });
        let in_release = point(px(900.), px(600.));
        let scrolled = scroll_frames(window, in_release, 40);
        frames(&mut report, "scroll that release", scrolled);
        let (top, rows) = releases.read_with(window, |view, _| view.detail_scroll());
        assert!(top > 2, "scrolled to row {top}");
        assert_eq!(rows, 1 + ASSETS + 1);
        let scrolled = scroll_frames(window, in_list, 40);
        frames(&mut report, "scroll the releases", scrolled);
        // On past the files, into the notes. They are one row, built
        // whole while any of it shows, as a comment is: no budget is
        // held to it (see the limits in docs/performance.md).
        for _ in 0..20 {
            if releases.read_with(window, |view, _| view.detail_scroll().0) > ASSETS {
                break;
            }
            window.simulate_event(gpui_kit::ScrollEvent {
                position: in_release,
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-3_000.))),
                ..Default::default()
            });
            window.update(|window, cx| window.draw(cx).clear(cx));
        }
        let (slowest, median) = scroll_frames(window, in_release, 40);
        report.record("scroll its notes: median frame", median, None);
        report.record("scroll its notes: slowest frame", slowest, None);
        let (top, _) = releases.read_with(window, |view, _| view.detail_scroll());
        assert_eq!(top, 1 + ASSETS, "scrolled to the notes");

        // The Inbox, full.
        let inbox = cx.new(|cx| InboxView::new(model.clone(), cx));
        let (_screen, window) = cx.add_window_view({
            let (list, view) = (inbox.clone(), inbox.clone());
            move |_, _| Beside {
                list: list.into(),
                detail: Box::new(move |cx| InboxView::render_detail(&view, cx)),
            }
        });
        window.simulate_resize(size(px(1400.), px(900.)));
        let started = Instant::now();
        inbox.update(window, |inbox, cx| inbox.set_hosted_env(env.clone(), cx));
        settle(window);
        report.record(
            &format!("open an inbox of {NOTIFICATIONS} notifications"),
            started.elapsed(),
            Some(OPEN_MS),
        );
        inbox.read_with(window, |view, _| {
            assert_eq!(view.notifications().len(), NOTIFICATIONS);
        });
        let scrolled = scroll_frames(window, in_list, 40);
        frames(&mut report, "scroll that inbox", scrolled);

        let misses: Vec<_> = report
            .0
            .iter()
            .filter(|(_, took, budget)| budget.is_some_and(|b| *took > b))
            .map(|(name, _, _)| name.as_str())
            .collect();
        println!("misses: {misses:?}");
    }
}
