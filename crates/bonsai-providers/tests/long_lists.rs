//! A pull request with more changed files or commits than one page of a
//! host's list holds: every page is read, up to the most that are, and
//! the files say when there are more than that. And the lines each host's
//! files are counted to add and take away, whatever the lines read like.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, GitHub, GitLab, Gitea, LineTarget, MOST_CHANGED_FILES, Method,
    Provider, Response, count_lines,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

type Script = Vec<(Method, String, Response)>;

fn recorded(script: &Script) -> Recorded {
    Recorded::new(
        script
            .iter()
            .map(|(method, url, response)| (*method, url.as_str(), response.clone()))
            .collect(),
    )
}

fn get(url: impl Into<String>, response: Response) -> (Method, String, Response) {
    (Method::Get, url.into(), response)
}

/// `[a, b, c]` of what `one` writes for each of `range`.
fn list(range: std::ops::Range<usize>, one: impl Fn(usize) -> String) -> String {
    format!("[{}]", range.map(one).collect::<Vec<_>>().join(","))
}

fn next(response: Response, url: &str) -> Response {
    with_header(response, "Link", &format!(r#"<{url}>; rel="next""#))
}

// ----- Azure DevOps -----

const AZURE: &str = "https://dev.azure.com/fabrikam/Fiber/_apis/git/repositories/app";
const AZURE_FULL: &str = "fabrikam/Fiber/app";

/// Entries `range` of an iteration's changes: files moved alone, whose
/// one blob isn't read. The page says where the next starts when `more`.
fn azure_changes(range: std::ops::Range<usize>, more: bool) -> Response {
    let end = range.end;
    let entries = list(range, |n| {
        format!(
            r#"{{"changeTrackingId":{id},"changeId":{id},"item":{{"objectId":"b{n}","originalObjectId":"b{n}","path":"/src/f{n}.rs"}},"changeType":"rename","originalPath":"/old/f{n}.rs"}}"#,
            id = n + 1
        )
    });
    let paging = if more {
        format!(r#","nextSkip":{end},"nextTop":100"#)
    } else {
        String::new()
    };
    json(200, &format!(r#"{{"changeEntries":{entries}{paging}}}"#))
}

fn azure_iterations() -> (Method, String, Response) {
    get(
        format!("{AZURE}/pullRequests/22/iterations?api-version=7.1"),
        json(200, r#"{"value":[{"id":2}],"count":1}"#),
    )
}

/// Where page `page` (from 0) of the iteration's changes is asked for.
fn azure_changes_url(page: usize) -> String {
    let skip = if page == 0 {
        String::new()
    } else {
        format!("&$skip={}", page * 100)
    };
    format!("{AZURE}/pullRequests/22/iterations/2/changes?$top=100{skip}&api-version=7.1")
}

#[test]
fn azure_devops_reads_every_page_of_the_changed_files() {
    let script = vec![
        azure_iterations(),
        get(azure_changes_url(0), azure_changes(0..100, true)),
        get(azure_changes_url(1), azure_changes(100..200, true)),
        get(azure_changes_url(2), azure_changes(200..203, false)),
    ];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let files = block_on(azure.changed_files("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(files.len(), 203);
    assert_eq!(files[0].path, "src/f0.rs");
    assert_eq!(files[100].path, "src/f100.rs");
    assert_eq!(files[202].path, "src/f202.rs");
    assert!(client.finished());
}

/// A server that doesn't say where the next page starts is asked for the
/// one after a full page all the same.
#[test]
fn azure_devops_follows_a_full_page_that_names_no_next() {
    let script = vec![
        azure_iterations(),
        get(azure_changes_url(0), azure_changes(0..100, false)),
        get(azure_changes_url(1), azure_changes(100..101, false)),
    ];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(listed.files.len(), 101);
    assert!(!listed.more);
    assert!(client.finished());

    // And the page after the last is empty: nothing more.
    let script = vec![
        azure_iterations(),
        get(azure_changes_url(0), azure_changes(0..100, false)),
        get(azure_changes_url(1), azure_changes(100..100, false)),
    ];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(listed.files.len(), 100);
    assert!(!listed.more);
    assert!(client.finished());
}

#[test]
fn azure_devops_stops_at_the_most_files_and_says_there_are_more() {
    let pages = MOST_CHANGED_FILES / 100;
    let mut script = vec![azure_iterations()];
    for page in 0..pages {
        script.push(get(
            azure_changes_url(page),
            azure_changes(page * 100..(page + 1) * 100, true),
        ));
    }
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(listed.files.len(), MOST_CHANGED_FILES);
    assert!(listed.more);
    // No page past the last one read was asked for.
    assert!(client.finished());
    assert_eq!(client.requests().len(), pages + 1);

    // All of a pull request's files, one page: no more.
    let script = vec![
        azure_iterations(),
        get(azure_changes_url(0), azure_changes(0..3, false)),
    ];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (3, false));
}

/// Answers every blob with its own name as its one line.
struct Blobs<'a>(&'a Recorded, std::sync::atomic::AtomicUsize);
impl bonsai_providers::HttpClient for &Blobs<'_> {
    fn send(
        &self,
        request: bonsai_providers::Request,
    ) -> bonsai_providers::BoxFuture<'_, Result<Response, String>> {
        if let Some((_, id)) = request.url.split_once("/blobs/") {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let body = format!("{}\n", id.split('?').next().unwrap_or_default());
            return Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            });
        }
        self.0.send(request)
    }
}

/// Only the first files' lines are made, two blobs read for each: the
/// ones after are listed without.
#[test]
fn azure_devops_makes_the_lines_of_the_first_files_only() {
    let edits = |range: std::ops::Range<usize>, more: bool| {
        let end = range.end;
        let entries = list(range, |n| {
            format!(
                r#"{{"changeTrackingId":{id},"changeId":{id},"item":{{"objectId":"new{n}","originalObjectId":"old{n}","path":"/src/f{n}.rs"}},"changeType":"edit"}}"#,
                id = n + 1
            )
        });
        let paging = if more {
            format!(r#","nextSkip":{end},"nextTop":100"#)
        } else {
            String::new()
        };
        json(200, &format!(r#"{{"changeEntries":{entries}{paging}}}"#))
    };
    let script = vec![
        azure_iterations(),
        get(azure_changes_url(0), edits(0..100, true)),
        get(azure_changes_url(1), edits(100..200, true)),
        get(azure_changes_url(2), edits(200..300, true)),
        get(azure_changes_url(3), edits(300..305, false)),
    ];
    let lists = recorded(&script);
    let client = Blobs(&lists, std::sync::atomic::AtomicUsize::new(0));
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (305, false));
    assert_eq!(
        listed.files[299].patch.as_deref(),
        Some("@@ -1,1 +1,1 @@\n-old299\n+new299")
    );
    assert_eq!(
        (listed.files[299].additions, listed.files[299].deletions),
        (1, 1)
    );
    assert_eq!(listed.files[300].patch, None);
    assert_eq!(listed.files[304].path, "src/f304.rs");
    assert_eq!(client.1.load(std::sync::atomic::Ordering::SeqCst), 600);
}

/// A thread on a file past the first page of changes still names the
/// change it is on, so Azure DevOps follows it through later pushes.
#[test]
fn azure_devops_finds_a_later_pages_file_for_a_new_thread() {
    let thread = r#"{"id":151,"publishedDate":"2026-11-02T10:00:00Z","comments":[{"id":1,"parentCommentId":0,"author":{"displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"},"content":"Why?","publishedDate":"2026-11-02T10:00:00Z","commentType":"text"}],"status":"active","threadContext":{"filePath":"/src/f150.rs","rightFileStart":{"line":1,"offset":1},"rightFileEnd":{"line":1,"offset":1}},"isDeleted":false}"#;
    let script = vec![
        azure_iterations(),
        get(azure_changes_url(0), azure_changes(0..100, true)),
        // The file is on this page: the one after isn't asked for.
        get(azure_changes_url(1), azure_changes(100..200, true)),
        (
            Method::Post,
            format!("{AZURE}/pullRequests/22/threads?api-version=7.1"),
            json(200, thread),
        ),
    ];
    let client = recorded(&script);
    let target = LineTarget {
        path: "src/f150.rs".into(),
        old_path: None,
        old_line: None,
        new_line: Some(1),
        start: None,
    };
    block_on(
        AzureDevOps::new(&client, "dev.azure.com")
            .add_line_comment("pat", AZURE_FULL, 22, "abc", &target, "Why?"),
    )
    .unwrap();
    assert!(client.finished());
    let requests = client.requests();
    let body: serde_json::Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert_eq!(
        body["pullRequestThreadContext"],
        serde_json::json!({
            "changeTrackingId": 151,
            "iterationContext": {"firstComparingIteration": 2, "secondComparingIteration": 2},
        })
    );
}

#[test]
fn azure_devops_reads_every_page_of_the_commits() {
    let commits = |range: std::ops::Range<usize>| {
        let value = list(range, |n| {
            format!(
                r#"{{"commitId":"c{n}","author":{{"name":"Ada","date":"2026-11-01T10:{:02}:{:02}Z"}},"comment":"Commit {n}"}}"#,
                n / 60,
                n % 60
            )
        });
        json(200, &format!(r#"{{"value":{value}}}"#))
    };
    let first = format!("{AZURE}/pullRequests/22/commits?$top=100&api-version=7.1");
    let script = vec![
        get(
            first.clone(),
            with_header(commits(0..100), "x-ms-continuationtoken", "page 2"),
        ),
        get(
            format!("{first}&continuationToken=page%202"),
            commits(100..130),
        ),
    ];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let commits = block_on(azure.pull_commits("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(commits.len(), 130);
    assert_eq!(commits[0].sha, "c0");
    assert_eq!(commits[129].sha, "c129");
    assert!(client.finished());
}

// ----- GitLab -----

const GITLAB: &str = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4";

fn gitlab_diffs(range: std::ops::Range<usize>) -> Response {
    json(
        200,
        &list(range, |n| {
            format!(
                r#"{{"old_path":"f{n}.rs","new_path":"f{n}.rs","new_file":false,"renamed_file":false,"deleted_file":false,"diff":"@@ -1 +1 @@\n-a\n+b\n"}}"#
            )
        }),
    )
}

#[test]
fn gitlab_reads_every_page_of_the_changed_files() {
    let first = format!("{GITLAB}/diffs?per_page=100");
    let second = format!("{GITLAB}/diffs?page=2&per_page=100");
    let script = vec![
        get(first.clone(), next(gitlab_diffs(0..100), &second)),
        get(second, gitlab_diffs(100..140)),
    ];
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).changed_file_list("t", "team/engine", 4)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (140, false));
    assert_eq!(listed.files[139].path, "f139.rs");
    assert!(client.finished());

    // A next page somewhere else isn't followed: the token stays here.
    let elsewhere = "https://elsewhere.test/api/v4/diffs?page=2";
    let script = vec![get(first.clone(), next(gitlab_diffs(0..100), elsewhere))];
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).changed_file_list("t", "team/engine", 4)).unwrap();
    assert_eq!(listed.files.len(), 100);
    assert!(client.finished());

    // A server whose links name another address than the one signed in
    // to still numbers its next page: that one is asked for here.
    let script = vec![
        get(
            first.clone(),
            with_header(next(gitlab_diffs(0..100), elsewhere), "X-Next-Page", "2"),
        ),
        get(
            format!("{first}&page=2"),
            with_header(gitlab_diffs(100..105), "X-Next-Page", ""),
        ),
    ];
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).changed_file_list("t", "team/engine", 4)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (105, false));
    assert!(client.finished());
}

#[test]
fn gitlab_stops_at_the_most_files_and_says_there_are_more() {
    let pages = MOST_CHANGED_FILES / 100;
    let url = |page: usize| {
        if page == 0 {
            format!("{GITLAB}/diffs?per_page=100")
        } else {
            format!("{GITLAB}/diffs?page={}&per_page=100", page + 1)
        }
    };
    let script: Script = (0..pages)
        .map(|page| {
            get(
                url(page),
                next(gitlab_diffs(page * 100..(page + 1) * 100), &url(page + 1)),
            )
        })
        .collect();
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).changed_file_list("t", "team/engine", 4)).unwrap();
    assert_eq!(listed.files.len(), MOST_CHANGED_FILES);
    assert!(listed.more);
    assert!(client.finished());
}

// ----- Gitea -----

const GITEA: &str = "https://codeberg.org/api/v1/repos/ada/engine/pulls/1";

fn gitea_files(range: std::ops::Range<usize>) -> Response {
    json(
        200,
        &list(range, |n| {
            format!(r#"{{"filename":"f{n}.rs","status":"changed","additions":1,"deletions":1}}"#)
        }),
    )
}

/// Gitea gives a page of 50 unless it is set up otherwise, whatever is
/// asked for.
#[test]
fn gitea_reads_every_page_of_the_changed_files() {
    let first = format!("{GITEA}/files?limit=100");
    let second = format!("{GITEA}/files?limit=50&page=2");
    let third = format!("{GITEA}/files?limit=50&page=3");
    let diff = || get(format!("{GITEA}.diff"), json(200, ""));
    let script = vec![
        get(first.clone(), next(gitea_files(0..50), &second)),
        get(second, next(gitea_files(50..100), &third)),
        get(third, gitea_files(100..120)),
        diff(),
    ];
    let client = recorded(&script);
    let listed =
        block_on(Gitea::new(&client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
            .unwrap();
    assert_eq!((listed.files.len(), listed.more), (120, false));
    assert_eq!(listed.files[119].path, "f119.rs");
    assert!(client.finished());

    // A server that says only that there is more (its `Link` names
    // another address than the one signed in to) is asked for the next
    // page by its number.
    let script = vec![
        get(
            first.clone(),
            with_header(
                next(
                    gitea_files(0..50),
                    "http://internal:3000/api/v1/repos/ada/engine/pulls/1/files?page=2",
                ),
                "X-HasMore",
                "true",
            ),
        ),
        get(
            format!("{first}&page=2"),
            with_header(gitea_files(50..60), "X-HasMore", "false"),
        ),
        diff(),
    ];
    let client = recorded(&script);
    let listed =
        block_on(Gitea::new(&client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
            .unwrap();
    assert_eq!((listed.files.len(), listed.more), (60, false));
    assert!(client.finished());
}

#[test]
fn gitea_stops_at_the_most_files_and_says_there_are_more() {
    let pages = MOST_CHANGED_FILES / 50;
    let url = |page: usize| {
        if page == 0 {
            format!("{GITEA}/files?limit=100")
        } else {
            format!("{GITEA}/files?limit=50&page={}", page + 1)
        }
    };
    let mut script: Script = (0..pages)
        .map(|page| {
            get(
                url(page),
                next(gitea_files(page * 50..(page + 1) * 50), &url(page + 1)),
            )
        })
        .collect();
    script.push(get(format!("{GITEA}.diff"), json(200, "")));
    let client = recorded(&script);
    let listed =
        block_on(Gitea::new(&client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
            .unwrap();
    assert_eq!(listed.files.len(), MOST_CHANGED_FILES);
    assert!(listed.more);
    assert!(client.finished());
}

// ----- Bitbucket -----

const BITBUCKET: &str =
    "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12";

fn bitbucket_stats(range: std::ops::Range<usize>, next: Option<&str>) -> Response {
    let values = list(range, |n| {
        format!(
            r#"{{"status":"modified","lines_added":1,"lines_removed":1,"old":{{"path":"f{n}.md"}},"new":{{"path":"f{n}.md"}}}}"#
        )
    });
    let next = next.map_or_else(String::new, |url| format!(r#","next":"{url}""#));
    json(200, &format!(r#"{{"values":{values}{next}}}"#))
}

#[test]
fn bitbucket_reads_every_page_of_the_changed_files() {
    let first = format!("{BITBUCKET}/diffstat?pagelen=100");
    let second = format!("{BITBUCKET}/diffstat?pagelen=100&page=2");
    let script = vec![
        get(first, bitbucket_stats(0..100, Some(&second))),
        get(second, bitbucket_stats(100..117, None)),
        get(format!("{BITBUCKET}/diff"), json(200, "")),
    ];
    let client = recorded(&script);
    let listed =
        block_on(Bitbucket::new(&client).changed_file_list("t", "analytical/engine", 12)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (117, false));
    assert_eq!(listed.files[116].path, "f116.md");
    assert!(client.finished());
}

#[test]
fn bitbucket_stops_at_the_most_files_and_says_there_are_more() {
    let pages = MOST_CHANGED_FILES / 100;
    let url = |page: usize| {
        if page == 0 {
            format!("{BITBUCKET}/diffstat?pagelen=100")
        } else {
            format!("{BITBUCKET}/diffstat?pagelen=100&page={}", page + 1)
        }
    };
    let mut script: Script = (0..pages)
        .map(|page| {
            get(
                url(page),
                bitbucket_stats(page * 100..(page + 1) * 100, Some(&url(page + 1))),
            )
        })
        .collect();
    script.push(get(format!("{BITBUCKET}/diff"), json(200, "")));
    let client = recorded(&script);
    let listed =
        block_on(Bitbucket::new(&client).changed_file_list("t", "analytical/engine", 12)).unwrap();
    assert_eq!(listed.files.len(), MOST_CHANGED_FILES);
    assert!(listed.more);
    assert!(client.finished());
}

#[test]
fn bitbucket_reads_every_page_of_the_commits() {
    let commits = |range: std::ops::Range<usize>, next: Option<&str>| {
        // Newest first.
        let values = list(range, |n| {
            format!(
                r#"{{"hash":"c{n}","message":"Commit {n}","date":"2026-11-01T10:00:00Z","author":{{"raw":"Ada <ada@example.com>"}}}}"#
            )
        });
        let next = next.map_or_else(String::new, |url| format!(r#","next":"{url}""#));
        json(200, &format!(r#"{{"values":{values}{next}}}"#))
    };
    let first = format!("{BITBUCKET}/commits?pagelen=100");
    let second = format!("{BITBUCKET}/commits?pagelen=100&page=2");
    let script = vec![
        get(first, commits(0..100, Some(&second))),
        get(second, commits(100..125, None)),
    ];
    let client = recorded(&script);
    let commits =
        block_on(Bitbucket::new(&client).pull_commits("t", "analytical/engine", 12)).unwrap();
    assert_eq!(commits.len(), 125);
    // Oldest first, as the others list them.
    assert_eq!(commits[0].sha, "c124");
    assert_eq!(commits[124].sha, "c0");
    assert!(client.finished());
}

// ----- GitHub -----

const GITHUB: &str = "https://api.github.com/repos/ada/engine/pulls/7";

fn github_files(range: std::ops::Range<usize>) -> Response {
    json(
        200,
        &list(range, |n| {
            format!(r#"{{"filename":"f{n}.rs","status":"modified","additions":1,"deletions":1}}"#)
        }),
    )
}

/// GitHub lists 3,000 files at most and doesn't say when there are more.
#[test]
fn github_says_when_it_lists_as_many_files_as_it_ever_does() {
    let url = |page: usize| {
        if page == 0 {
            format!("{GITHUB}/files?per_page=100")
        } else {
            format!("{GITHUB}/files?per_page=100&page={}", page + 1)
        }
    };
    let script: Script = (0..30)
        .map(|page| {
            let files = github_files(page * 100..(page + 1) * 100);
            get(
                url(page),
                if page < 29 {
                    next(files, &url(page + 1))
                } else {
                    files
                },
            )
        })
        .collect();
    let client = recorded(&script);
    let listed = block_on(GitHub::new(&client).changed_file_list("t", "ada/engine", 7)).unwrap();
    assert_eq!(listed.files.len(), 3000);
    assert!(listed.more);
    assert!(client.finished());

    // Fewer than that are all of them.
    let script = vec![
        get(url(0), next(github_files(0..100), &url(1))),
        get(url(1), github_files(100..101)),
    ];
    let client = recorded(&script);
    let listed = block_on(GitHub::new(&client).changed_file_list("t", "ada/engine", 7)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (101, false));

    // A next page somewhere else isn't followed: the token stays here.
    let script = vec![get(
        url(0),
        next(github_files(0..100), "https://elsewhere.test/files?page=2"),
    )];
    let client = recorded(&script);
    let listed = block_on(GitHub::new(&client).changed_file_list("t", "ada/engine", 7)).unwrap();
    assert_eq!(listed.files.len(), 100);
    assert!(client.finished());
}

// ----- Lines that read like a file's header -----

/// A hunk that takes away `-- note` and `--- rule`, and adds `++i` and
/// `+++ b/x`: four lines that read like a file's `---` and `+++`.
const HEADER_LIKE: &str = "@@ -1,4 +1,4 @@\n keep\n--- note\n---- rule\n+++i\n++++ b/x\n last";

#[test]
fn counts_lines_that_read_like_a_files_header() {
    // A file's hunks alone.
    assert_eq!(count_lines(HEADER_LIKE), (2, 2));
    // Whole files, headers and all: theirs aren't lines.
    let whole = format!(
        "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n{HEADER_LIKE}\ndiff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1,2 @@\n-a\n+b\n+c\n"
    );
    assert_eq!(count_lines(&whole), (4, 3));
    // A hunk's length left out is 1; "no newline" is no line.
    assert_eq!(
        count_lines(
            "@@ -1 +1 @@\n--- a\n\\ No newline at end of file\n+++ b\n\\ No newline at end of file"
        ),
        (1, 1)
    );
    // Two hunks, the second after a section name that reads like one.
    assert_eq!(
        count_lines("@@ -1,2 +1 @@ fn x\n a\n--- gone\n@@ -9 +8,2 @@ --- x\n b\n+++ here"),
        (1, 1)
    );
    // Context that lost its one space still counts as a line of both.
    assert_eq!(count_lines("@@ -1,3 +1,3 @@\n a\n\n--- b\n+++ c"), (1, 1));
    // A combined diff's header doesn't say how long: all are lines.
    assert_eq!(count_lines("@@@ -1,2 -1,2 +1,2 @@@\n--- a\n+++ b"), (1, 1));
    // No header of any kind: lines alone.
    assert_eq!(count_lines("--- a\n+++ b\n c"), (1, 1));
    assert_eq!(count_lines(""), (0, 0));
}

#[test]
fn gitlab_counts_lines_that_read_like_a_files_header() {
    let diff = serde_json::Value::String(HEADER_LIKE.to_owned());
    let script = vec![get(
        format!("{GITLAB}/diffs?per_page=100"),
        json(
            200,
            &format!(
                r#"[{{"old_path":"a.sql","new_path":"a.sql","new_file":false,"renamed_file":false,"deleted_file":false,"diff":{diff}}}]"#
            ),
        ),
    )];
    let client = recorded(&script);
    let files = block_on(GitLab::new(&client).changed_files("t", "team/engine", 4)).unwrap();
    assert_eq!((files[0].additions, files[0].deletions), (2, 2));
}

/// Gitea's and Forgejo's files come with their counts; one that sends
/// none has them counted from the pull request's diff.
#[test]
fn gitea_counts_lines_that_read_like_a_files_header() {
    let script = vec![
        get(
            format!("{GITEA}/files?limit=100"),
            json(
                200,
                r#"[{"filename":"a.sql","status":"changed","additions":0,"deletions":0},{"filename":"b.c","status":"changed"}]"#,
            ),
        ),
        get(
            format!("{GITEA}.diff"),
            json(
                200,
                &format!(
                    "diff --git a/a.sql b/a.sql\nindex 1..2 100644\n--- a/a.sql\n+++ b/a.sql\n{HEADER_LIKE}\ndiff --git a/b.c b/b.c\n--- a/b.c\n+++ b/b.c\n@@ -1 +1 @@\n---i;\n+++i;\n"
                ),
            ),
        ),
    ];
    let client = recorded(&script);
    let files =
        block_on(Gitea::new(&client, "codeberg.org").changed_files("t", "ada/engine", 1)).unwrap();
    assert_eq!(files[0].patch.as_deref(), Some(HEADER_LIKE));
    assert_eq!((files[0].additions, files[0].deletions), (2, 2));
    assert_eq!((files[1].additions, files[1].deletions), (1, 1));
}

/// GitHub and Bitbucket say how many lines themselves, and are believed;
/// the hunks are kept whole whatever their lines read like.
#[test]
fn github_and_bitbucket_keep_lines_that_read_like_a_files_header() {
    let patch = serde_json::Value::String(HEADER_LIKE.to_owned());
    let script = vec![get(
        format!("{GITHUB}/files?per_page=100"),
        json(
            200,
            &format!(
                r#"[{{"filename":"a.sql","status":"modified","additions":2,"deletions":2,"patch":{patch}}}]"#
            ),
        ),
    )];
    let client = recorded(&script);
    let files = block_on(GitHub::new(&client).changed_files("t", "ada/engine", 7)).unwrap();
    assert_eq!((files[0].additions, files[0].deletions), (2, 2));
    assert_eq!(
        count_lines(files[0].patch.as_deref().unwrap()),
        (files[0].additions, files[0].deletions)
    );

    let script = vec![
        get(
            format!("{BITBUCKET}/diffstat?pagelen=100"),
            json(
                200,
                r#"{"values":[{"status":"modified","lines_added":2,"lines_removed":2,"old":{"path":"a.sql"},"new":{"path":"a.sql"}}]}"#,
            ),
        ),
        get(
            format!("{BITBUCKET}/diff"),
            json(
                200,
                &format!("diff --git a/a.sql b/a.sql\n--- a/a.sql\n+++ b/a.sql\n{HEADER_LIKE}\n"),
            ),
        ),
    ];
    let client = recorded(&script);
    let files =
        block_on(Bitbucket::new(&client).changed_files("t", "analytical/engine", 12)).unwrap();
    assert_eq!(files[0].patch.as_deref(), Some(HEADER_LIKE));
    assert_eq!(
        count_lines(files[0].patch.as_deref().unwrap()),
        (files[0].additions, files[0].deletions)
    );
}

/// Azure DevOps's hunks are made here, and counted as they are made.
#[test]
fn azure_devops_counts_lines_that_read_like_a_files_header() {
    let blob = |text: &str| Response {
        status: 200,
        headers: vec![("Content-Type".into(), "application/octet-stream".into())],
        body: text.as_bytes().to_vec(),
    };
    let blob_url = |id: &str| format!("{AZURE}/blobs/{id}?$format=octetStream&api-version=7.1");
    let script = vec![
        azure_iterations(),
        get(
            azure_changes_url(0),
            json(
                200,
                r#"{"changeEntries":[{"changeTrackingId":1,"changeId":1,"item":{"objectId":"hdr00002","originalObjectId":"hdr00001","path":"/a.sql"},"changeType":"edit"}]}"#,
            ),
        ),
        get(
            blob_url("hdr00001"),
            blob("keep\n-- note\n--- rule\nlast\n"),
        ),
        get(blob_url("hdr00002"), blob("keep\n++i\n+++ b/x\nlast\n")),
    ];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let files = block_on(azure.changed_files("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((files[0].additions, files[0].deletions), (2, 2));
    assert_eq!(count_lines(files[0].patch.as_deref().unwrap()), (2, 2));
}
