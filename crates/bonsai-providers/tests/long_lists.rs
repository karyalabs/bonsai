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
        get(azure_changes_url(2), edits(200..205, false)),
    ];
    let lists = recorded(&script);
    let client = Blobs(&lists, std::sync::atomic::AtomicUsize::new(0));
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (205, false));
    assert_eq!(
        listed.files[149].patch.as_deref(),
        Some("@@ -1,1 +1,1 @@\n-old149\n+new149")
    );
    assert_eq!(
        (listed.files[149].additions, listed.files[149].deletions),
        (1, 1)
    );
    // 150 files' lines, 300 blobs: as many as a large pull request has
    // read each time its files are.
    assert_eq!(listed.files[150].patch, None);
    assert_eq!(listed.files[204].path, "src/f204.rs");
    assert_eq!(client.1.load(std::sync::atomic::Ordering::SeqCst), 300);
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

    // A next page somewhere else isn't followed, so the token stays
    // here: the page after this one is asked for at the address signed
    // in to. Before, the list ended at its first page as if that were
    // all of it.
    let elsewhere = "https://elsewhere.test/api/v4/diffs?page=2";
    let script = vec![
        get(first.clone(), next(gitlab_diffs(0..100), elsewhere)),
        get(format!("{first}&page=2"), gitlab_diffs(100..103)),
    ];
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).changed_file_list("t", "team/engine", 4)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (103, false));
    assert!(client.finished());
    assert!(
        client
            .requests()
            .iter()
            .all(|request| request.url.starts_with("https://gitlab.com/"))
    );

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

    // A next page somewhere else isn't followed, so the token stays
    // here: the page after this one is asked for at the address signed
    // in to, as a GitHub Enterprise Server whose links name another
    // form of its address needs. Before, the list ended at its first 100
    // files as if they were all of them.
    let script = vec![
        get(
            url(0),
            next(github_files(0..100), "https://elsewhere.test/files?page=2"),
        ),
        get(
            format!("{}&page=2", url(0)),
            next(
                github_files(100..200),
                "https://elsewhere.test/files?page=3",
            ),
        ),
        get(format!("{}&page=3", url(0)), github_files(200..204)),
    ];
    let client = recorded(&script);
    let listed = block_on(GitHub::new(&client).changed_file_list("t", "ada/engine", 7)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (204, false));
    assert!(client.finished());
    assert!(
        client
            .requests()
            .iter()
            .all(|request| request.url.starts_with("https://api.github.com/"))
    );
}

/// A GitHub Enterprise Server signed in to by one name, whose `Link`
/// headers name it by another.
#[test]
fn github_enterprise_reads_on_when_its_links_name_another_address() {
    let first = "https://ghe.example.test/api/v3/repos/ada/engine/pulls/7/files?per_page=100";
    let script = vec![
        get(
            first,
            next(
                github_files(0..100),
                "https://ghe-internal.example.test/api/v3/repositories/9/pulls/7/files?per_page=100&page=2",
            ),
        ),
        get(format!("{first}&page=2"), github_files(100..130)),
    ];
    let client = recorded(&script);
    let github = GitHub::enterprise(&client, "ghe.example.test");
    let listed = block_on(github.changed_file_list("t", "ada/engine", 7)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (130, false));
    assert!(client.finished());
}

// ----- A next page named at another address -----

#[test]
fn gitea_reads_on_when_its_link_names_another_address() {
    let first = format!("{GITEA}/files?limit=100");
    let elsewhere = "http://internal:3000/api/v1/repos/ada/engine/pulls/1/files?page=2";
    // No `X-HasMore` either: the link alone says there is a next page.
    let script = vec![
        get(first.clone(), next(gitea_files(0..50), elsewhere)),
        get(format!("{first}&page=2"), gitea_files(50..57)),
        get(format!("{GITEA}.diff"), json(200, "")),
    ];
    let client = recorded(&script);
    let listed =
        block_on(Gitea::new(&client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
            .unwrap();
    assert_eq!((listed.files.len(), listed.more), (57, false));
    assert!(client.finished());
}

#[test]
fn bitbucket_reads_on_when_its_next_names_another_address() {
    let first = format!("{BITBUCKET}/diffstat?pagelen=100");
    let elsewhere = "https://elsewhere.test/2.0/diffstat?page=2";
    let script = vec![
        get(first.clone(), bitbucket_stats(0..100, Some(elsewhere))),
        get(format!("{first}&page=2"), bitbucket_stats(100..109, None)),
        get(format!("{BITBUCKET}/diff"), json(200, "")),
    ];
    let client = recorded(&script);
    let listed =
        block_on(Bitbucket::new(&client).changed_file_list("t", "analytical/engine", 12)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (109, false));
    assert!(client.finished());
    assert!(
        client
            .requests()
            .iter()
            .all(|request| request.url.starts_with("https://api.bitbucket.org/"))
    );
}

// ----- A page after the first that isn't answered -----

/// Each host's first page of 100 files (50 on Gitea) naming a second,
/// then `second` for that one, then what the host reads after its list.
fn second_page_script(host: &str, second: Response) -> Script {
    match host {
        "github" => {
            let first = format!("{GITHUB}/files?per_page=100");
            let two = format!("{GITHUB}/files?per_page=100&page=2");
            vec![
                get(first, next(github_files(0..100), &two)),
                get(two, second),
            ]
        }
        "gitlab" => {
            let first = format!("{GITLAB}/diffs?per_page=100");
            let two = format!("{GITLAB}/diffs?page=2&per_page=100");
            vec![
                get(first, next(gitlab_diffs(0..100), &two)),
                get(two, second),
            ]
        }
        "gitea" => {
            let first = format!("{GITEA}/files?limit=100");
            let two = format!("{GITEA}/files?limit=50&page=2");
            vec![
                get(first, next(gitea_files(0..50), &two)),
                get(two, second),
                get(format!("{GITEA}.diff"), json(200, "")),
            ]
        }
        "bitbucket" => {
            let first = format!("{BITBUCKET}/diffstat?pagelen=100");
            let two = format!("{BITBUCKET}/diffstat?pagelen=100&page=2");
            vec![
                get(first, bitbucket_stats(0..100, Some(&two))),
                get(two, second),
                get(format!("{BITBUCKET}/diff"), json(200, "")),
            ]
        }
        _ => vec![
            azure_iterations(),
            get(azure_changes_url(0), azure_changes(0..100, true)),
            get(azure_changes_url(1), second),
        ],
    }
}

fn list_files(
    host: &str,
    client: &Recorded,
) -> Result<bonsai_providers::ChangedFiles, bonsai_providers::Error> {
    match host {
        "github" => block_on(GitHub::new(client).changed_file_list("t", "ada/engine", 7)),
        "gitlab" => block_on(GitLab::new(client).changed_file_list("t", "team/engine", 4)),
        "gitea" => {
            block_on(Gitea::new(client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
        }
        "bitbucket" => {
            block_on(Bitbucket::new(client).changed_file_list("t", "analytical/engine", 12))
        }
        _ => block_on(
            AzureDevOps::new(client, "dev.azure.com").changed_file_list("pat", AZURE_FULL, 22),
        ),
    }
}

const HOSTS: [&str; 5] = ["github", "gitlab", "gitea", "bitbucket", "azure"];

/// The files of the pages read stay when a later page isn't answered,
/// with why the rest are missing. Before, the whole read failed and the
/// pages already in were thrown away.
#[test]
fn a_later_page_that_isnt_answered_keeps_the_pages_read() {
    for host in HOSTS {
        let first = if host == "gitea" { 50 } else { 100 };
        // The host's own trouble.
        let script = second_page_script(host, json(502, ""));
        let client = recorded(&script);
        let listed = list_files(host, &client).unwrap_or_else(|error| panic!("{host}: {error}"));
        assert_eq!((listed.files.len(), listed.more), (first, true), "{host}");
        let why = listed.unread.expect(host);
        assert!(why.contains("502"), "{host}: {why}");
        assert_eq!(listed.lines_unread, None, "{host}");
        // The network's.
        let script = second_page_script(host, recorded::unreachable());
        let client = recorded(&script);
        let listed = list_files(host, &client).unwrap_or_else(|error| panic!("{host}: {error}"));
        assert_eq!((listed.files.len(), listed.more), (first, true), "{host}");
        assert!(listed.unread.is_some(), "{host}");
        // A rate limit.
        let limited = with_header(json(429, ""), "Retry-After", "60");
        let script = second_page_script(host, limited);
        let client = recorded(&script);
        let listed = list_files(host, &client).unwrap_or_else(|error| panic!("{host}: {error}"));
        assert_eq!((listed.files.len(), listed.more), (first, true), "{host}");
        assert!(listed.unread.is_some(), "{host}");
    }
}

/// A sign-in refused on a later page still fails the read, so it is
/// mended rather than read around; and a first page that isn't answered
/// fails as it did.
#[test]
fn a_refused_sign_in_on_a_later_page_fails_the_read() {
    for host in HOSTS {
        let mut script = second_page_script(host, json(401, ""));
        // Nothing is asked after it.
        script.truncate(if host == "azure" { 3 } else { 2 });
        if host == "gitlab" {
            // GitLab's 401 may be about the request: the token is tried.
            script.push(get("https://gitlab.com/api/v4/user", json(401, "")));
        }
        let client = recorded(&script);
        let error = list_files(host, &client).expect_err(host);
        assert!(
            matches!(error, bonsai_providers::Error::Unauthorized(_)),
            "{host}: {error:?}"
        );
        assert!(client.finished(), "{host}");

        let mut script = second_page_script(host, json(200, "[]"));
        script.truncate(if host == "azure" { 2 } else { 1 });
        script.last_mut().unwrap().2 = json(502, "");
        let client = recorded(&script);
        assert!(list_files(host, &client).is_err(), "{host}");
    }
}

/// Gitea's and Bitbucket's lines come from the pull request's diff, read
/// after the list: with the list cut short and the diff unanswered too
/// (a host that went down part-way), the files read show without lines
/// and say why. With the whole list in, a diff that isn't answered still
/// fails the read.
#[test]
fn a_cut_short_list_shows_without_the_diff_that_wasnt_answered() {
    for host in ["gitea", "bitbucket"] {
        let mut script = second_page_script(host, json(503, ""));
        script.last_mut().unwrap().2 = json(503, "");
        let client = recorded(&script);
        let listed = list_files(host, &client).unwrap_or_else(|error| panic!("{host}: {error}"));
        assert!(listed.more && listed.unread.is_some(), "{host}");
        assert!(listed.lines_unread.is_some(), "{host}");
        assert!(listed.files.iter().all(|file| file.patch.is_none()));

        let last = if host == "gitea" {
            gitea_files(50..60)
        } else {
            bitbucket_stats(100..110, None)
        };
        let mut script = second_page_script(host, last);
        script.last_mut().unwrap().2 = json(503, "");
        let client = recorded(&script);
        assert!(list_files(host, &client).is_err(), "{host}");
    }
}

// ----- Azure DevOps: a blob that isn't answered -----

/// Answers every blob with its own name as its one line, but the ones
/// of `fails` with that status (0 for no answer at all), and counts the
/// blobs asked for.
struct SomeBlobs<'a> {
    lists: &'a Recorded,
    fails: (&'static str, u16),
    asked: std::sync::atomic::AtomicUsize,
}
impl bonsai_providers::HttpClient for &SomeBlobs<'_> {
    fn send(
        &self,
        request: bonsai_providers::Request,
    ) -> bonsai_providers::BoxFuture<'_, Result<Response, String>> {
        if let Some((_, id)) = request.url.split_once("/blobs/") {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let id = id.split('?').next().unwrap_or_default().to_owned();
            let (fails, status) = self.fails;
            return Box::pin(async move {
                if id == fails && status == 0 {
                    return Err("connection reset".to_owned());
                }
                Ok(Response {
                    status: if id == fails { status } else { 200 },
                    headers: Vec::new(),
                    body: format!("{id}\n").into_bytes(),
                })
            });
        }
        self.lists.send(request)
    }
}

/// Forty edited files, each with blobs `{name}old{n}` and `{name}new{n}`
/// (what is made of a blob is remembered, so each test has its own).
fn azure_edits(name: &str) -> Script {
    let entries = list(0..40, |n| {
        format!(
            r#"{{"changeTrackingId":{id},"changeId":{id},"item":{{"objectId":"{name}new{n}","originalObjectId":"{name}old{n}","path":"/src/f{n}.rs"}},"changeType":"edit"}}"#,
            id = n + 1
        )
    });
    vec![
        azure_iterations(),
        get(
            azure_changes_url(0),
            json(200, &format!(r#"{{"changeEntries":{entries}}}"#)),
        ),
    ]
}

/// The files show, the ones before the blob that wasn't answered with
/// their lines and the rest without, and why; and the blobs after it
/// aren't asked for. Before, the one blob failed the whole read.
#[test]
fn azure_devops_shows_the_files_when_a_blob_isnt_answered() {
    for (name, status) in [("down", 503), ("reset", 0), ("limited", 429)] {
        let script = azure_edits(name);
        let lists = recorded(&script);
        let client = SomeBlobs {
            lists: &lists,
            fails: (Box::leak(format!("{name}new2").into_boxed_str()), status),
            asked: std::sync::atomic::AtomicUsize::new(0),
        };
        let azure = AzureDevOps::new(&client, "dev.azure.com");
        let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!((listed.files.len(), listed.more), (40, false), "{name}");
        assert_eq!(listed.unread, None);
        assert!(listed.lines_unread.is_some(), "{name}");
        assert_eq!(
            listed.files[1].patch.as_deref(),
            Some(format!("@@ -1,1 +1,1 @@\n-{name}old1\n+{name}new1").as_str())
        );
        assert!(listed.files[2..].iter().all(|file| file.patch.is_none()));
        assert_eq!(listed.files[39].path, "src/f39.rs");
        // Six files' blobs are read at once: the ones begun with the
        // failed one, and none after.
        let asked = client.asked.load(std::sync::atomic::Ordering::SeqCst);
        assert!(asked <= 16, "{name}: {asked} blobs asked for");
    }
}

#[test]
fn azure_devops_fails_the_files_when_a_blob_refuses_the_sign_in() {
    let script = azure_edits("signedout");
    let lists = recorded(&script);
    let client = SomeBlobs {
        lists: &lists,
        fails: ("signedoutnew2", 401),
        asked: std::sync::atomic::AtomicUsize::new(0),
    };
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let error = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap_err();
    assert!(
        matches!(error, bonsai_providers::Error::Unauthorized(_)),
        "{error:?}"
    );
}

// ----- Azure DevOps: exactly as many files as are read -----

/// A pull request of exactly the most files that are read, on a server
/// that doesn't say where the next page starts: the page after is asked
/// for, and being empty says these are all. Before, the full last page
/// was taken to mean more, and the files said some weren't shown.
#[test]
fn azure_devops_with_exactly_the_most_files_has_no_more() {
    let pages = MOST_CHANGED_FILES / 100;
    let mut script = vec![azure_iterations()];
    for page in 0..pages {
        script.push(get(
            azure_changes_url(page),
            azure_changes(page * 100..(page + 1) * 100, false),
        ));
    }
    script.push(get(azure_changes_url(pages), azure_changes(0..0, false)));
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(
        (listed.files.len(), listed.more),
        (MOST_CHANGED_FILES, false)
    );
    assert!(client.finished());

    // One that says where each next page starts, and names none after
    // the last.
    let mut script = vec![azure_iterations()];
    for page in 0..pages {
        script.push(get(
            azure_changes_url(page),
            azure_changes(page * 100..(page + 1) * 100, page + 1 < pages),
        ));
    }
    script.push(get(azure_changes_url(pages), azure_changes(0..0, false)));
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(
        (listed.files.len(), listed.more),
        (MOST_CHANGED_FILES, false)
    );

    // And one page more than the most is more.
    let mut script = vec![azure_iterations()];
    for page in 0..pages {
        script.push(get(
            azure_changes_url(page),
            azure_changes(page * 100..(page + 1) * 100, false),
        ));
    }
    script.push(get(
        azure_changes_url(pages),
        azure_changes(pages * 100..pages * 100 + 1, false),
    ));
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(
        (listed.files.len(), listed.more),
        (MOST_CHANGED_FILES, true)
    );
}

/// The most that are read is counted in files: entries that name no
/// file, which aren't shown, don't use it up.
#[test]
fn azure_devops_counts_the_most_in_files() {
    let pages = MOST_CHANGED_FILES / 100;
    // Five entries that name no file open the list, so the files end
    // five into an eleventh page.
    let unnamed = r#"{"changeTrackingId":0,"changeId":0,"changeType":"edit"}"#;
    let page = |page: usize| {
        let (from, to) = (page * 100, (page + 1) * 100);
        let files = if page == 0 { 0..95 } else { from - 5..to - 5 };
        let files = if page == pages {
            from - 5..MOST_CHANGED_FILES
        } else {
            files
        };
        let more = page < pages;
        let body = String::from_utf8(azure_changes(files, false).body).unwrap();
        let body = if page == 0 {
            body.replacen('[', &format!("[{},", [unnamed; 5].join(",")), 1)
        } else {
            body
        };
        let body = if more {
            format!(
                r#"{},"nextSkip":{to},"nextTop":100}}"#,
                body.trim_end_matches('}')
            )
        } else {
            body
        };
        json(200, &body)
    };
    let mut script = vec![azure_iterations()];
    for n in 0..=pages {
        script.push(get(azure_changes_url(n), page(n)));
    }
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(
        (listed.files.len(), listed.more),
        (MOST_CHANGED_FILES, false)
    );
    assert_eq!(listed.files[MOST_CHANGED_FILES - 1].path, "src/f999.rs");
    assert!(client.finished());
}

// ----- A server that takes no notice of the page asked for -----

/// Answers every request alike, and counts them.
struct Same(Response, std::sync::atomic::AtomicUsize);
impl Same {
    fn new(response: Response) -> Self {
        Self(response, std::sync::atomic::AtomicUsize::new(0))
    }
    fn asked(&self) -> usize {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }
}
impl bonsai_providers::HttpClient for &Same {
    fn send(
        &self,
        request: bonsai_providers::Request,
    ) -> bonsai_providers::BoxFuture<'_, Result<Response, String>> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // What follows a list of files: no diff, one iteration.
        let response = if request.url.ends_with("/pulls/1.diff") || request.url.ends_with("/diff") {
            json(200, "")
        } else if request.url.contains("/iterations?") {
            json(200, r#"{"value":[{"id":2}],"count":1}"#)
        } else {
            self.0.clone()
        };
        Box::pin(async move { Ok(response) })
    }
}

/// A server that answers the first page whatever page is asked for,
/// and says each time that another follows, is asked twice: the page
/// that holds what one already read did ends the list, which says it
/// isn't all. Before, the same files were read over and over, up to the
/// most that are, and shown ten or twenty times each.
#[test]
fn a_server_that_repeats_a_page_is_not_read_round_and_round() {
    // Gitea, saying only that there is more.
    let client = Same::new(with_header(gitea_files(0..50), "X-HasMore", "true"));
    let listed =
        block_on(Gitea::new(&client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
            .unwrap();
    assert_eq!((listed.files.len(), listed.more), (50, true), "gitea");
    // The two pages and the diff.
    assert_eq!(client.asked(), 3, "gitea");

    // Gitea, by a link to the page after the one asked for each time.
    let client = Same::new(next(
        gitea_files(0..50),
        &format!("{GITEA}/files?limit=50&page=2"),
    ));
    let listed =
        block_on(Gitea::new(&client, "codeberg.org").changed_file_list("t", "ada/engine", 1))
            .unwrap();
    assert_eq!((listed.files.len(), listed.more), (50, true), "gitea link");
    assert_eq!(client.asked(), 3, "gitea link");

    // GitLab, numbering the next page.
    let client = Same::new(with_header(gitlab_diffs(0..100), "X-Next-Page", "2"));
    let listed = block_on(GitLab::new(&client).changed_file_list("t", "team/engine", 4)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (100, true), "gitlab");
    assert_eq!(client.asked(), 2, "gitlab");

    // GitHub.
    let client = Same::new(next(
        github_files(0..100),
        &format!("{GITHUB}/files?per_page=100&page=2"),
    ));
    let listed = block_on(GitHub::new(&client).changed_file_list("t", "ada/engine", 7)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (100, true), "github");
    assert_eq!(client.asked(), 2, "github");

    // Bitbucket, whose guard this is modelled on.
    let client = Same::new(bitbucket_stats(
        0..100,
        Some(&format!("{BITBUCKET}/diffstat?pagelen=100&page=2")),
    ));
    let listed =
        block_on(Bitbucket::new(&client).changed_file_list("t", "analytical/engine", 12)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (100, true), "bitbucket");
    assert_eq!(client.asked(), 3, "bitbucket");

    // Azure DevOps, which takes no notice of `$skip`.
    let client = Same::new(azure_changes(0..100, true));
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.changed_file_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((listed.files.len(), listed.more), (100, true), "azure");
    // The iterations and the two pages.
    assert_eq!(client.asked(), 3, "azure");
}

/// Azure DevOps's commits go by a token: a server that gives a new one
/// each time with the same commits is asked twice.
#[test]
fn azure_devops_commits_that_repeat_are_not_read_round_and_round() {
    struct NewTokens(std::sync::atomic::AtomicUsize);
    impl bonsai_providers::HttpClient for &NewTokens {
        fn send(
            &self,
            _: bonsai_providers::Request,
        ) -> bonsai_providers::BoxFuture<'_, Result<Response, String>> {
            let asked = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let value = list(0..100, |n| {
                format!(
                    r#"{{"commitId":"c{n}","author":{{"name":"Ada","date":"2026-11-01T10:00:00Z"}},"comment":"Commit {n}"}}"#
                )
            });
            let response = with_header(
                json(200, &format!(r#"{{"value":{value}}}"#)),
                "x-ms-continuationtoken",
                &format!("token{asked}"),
            );
            Box::pin(async move { Ok(response) })
        }
    }
    let client = NewTokens(std::sync::atomic::AtomicUsize::new(0));
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let commits = block_on(azure.pull_commits("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!(commits.len(), 100);
    assert_eq!(client.0.load(std::sync::atomic::Ordering::SeqCst), 2);
}

// ----- More commits than are read -----

/// `range` of a pull request's commits as GitHub and Gitea list them.
fn github_commits(range: std::ops::Range<usize>) -> Response {
    json(
        200,
        &list(range, |n| {
            format!(
                r#"{{"sha":"c{n}","html_url":null,"commit":{{"message":"Commit {n}","author":{{"name":"Ada","date":"2026-11-01T10:00:00Z"}}}},"author":null}}"#
            )
        }),
    )
}

/// A pull request with more commits than the ten pages read of them
/// says so, on every host; one whose commits were all read doesn't.
/// Before, the list was cut without a word.
#[test]
fn says_when_a_pull_request_has_more_commits_than_were_read() {
    // GitHub: the first page and the newest nine, of twelve.
    let url = |page: usize| format!("{GITHUB}/commits?per_page=100&page={page}");
    let first = format!("{GITHUB}/commits?per_page=100");
    let mut script = vec![get(
        first.clone(),
        with_header(
            github_commits(0..100),
            "Link",
            &format!(r#"<{}>; rel="next", <{}>; rel="last""#, url(2), url(12)),
        ),
    )];
    script
        .extend((4..=12).map(|page| get(url(page), github_commits(page * 100..page * 100 + 100))));
    let client = recorded(&script);
    let listed = block_on(GitHub::new(&client).pull_commit_list("t", "ada/engine", 7)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (1000, true), "github");
    assert!(client.finished());
    let script = vec![
        get(first, next(github_commits(0..100), &url(2))),
        get(url(2), github_commits(100..130)),
    ];
    let client = recorded(&script);
    let listed = block_on(GitHub::new(&client).pull_commit_list("t", "ada/engine", 7)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (130, false), "github");

    // Gitea, a page after another: ten, with an eleventh named.
    let url = |page: usize| {
        if page == 1 {
            format!("{GITEA}/commits?limit=50")
        } else {
            format!("{GITEA}/commits?limit=50&page={page}")
        }
    };
    let script: Script = (1..=10)
        .map(|page| {
            get(
                url(page),
                next(github_commits(page * 50..page * 50 + 50), &url(page + 1)),
            )
        })
        .collect();
    let client = recorded(&script);
    let gitea = Gitea::new(&client, "codeberg.org");
    let listed = block_on(gitea.pull_commit_list("t", "ada/engine", 1)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (500, true), "gitea");
    assert!(client.finished());

    // GitLab.
    let commits = |range: std::ops::Range<usize>| {
        json(
            200,
            &list(range, |n| {
                format!(
                    r#"{{"id":"c{n}","title":"Commit {n}","message":"Commit {n}","author_name":"Ada","authored_date":"2026-11-01T10:00:00Z","web_url":null}}"#
                )
            }),
        )
    };
    let url = |page: usize| {
        if page == 1 {
            format!("{GITLAB}/commits?per_page=100")
        } else {
            format!("{GITLAB}/commits?per_page=100&page={page}")
        }
    };
    let script: Script = (1..=10)
        .map(|page| {
            get(
                url(page),
                next(commits(page * 100..page * 100 + 100), &url(page + 1)),
            )
        })
        .collect();
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).pull_commit_list("t", "team/engine", 4)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (1000, true), "gitlab");
    let script = vec![get(url(1), commits(0..3))];
    let client = recorded(&script);
    let listed = block_on(GitLab::new(&client).pull_commit_list("t", "team/engine", 4)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (3, false), "gitlab");

    // Bitbucket.
    let commits = |range: std::ops::Range<usize>, next: Option<String>| {
        let values = list(range, |n| {
            format!(
                r#"{{"hash":"c{n}","message":"Commit {n}","date":"2026-11-01T10:00:00Z","author":{{"raw":"Ada <ada@example.com>"}}}}"#
            )
        });
        let next = next.map_or_else(String::new, |url| format!(r#","next":"{url}""#));
        json(200, &format!(r#"{{"values":{values}{next}}}"#))
    };
    let url = |page: usize| {
        if page == 1 {
            format!("{BITBUCKET}/commits?pagelen=100")
        } else {
            format!("{BITBUCKET}/commits?pagelen=100&page={page}")
        }
    };
    let script: Script = (1..=10)
        .map(|page| {
            get(
                url(page),
                commits(page * 100..page * 100 + 100, Some(url(page + 1))),
            )
        })
        .collect();
    let client = recorded(&script);
    let listed =
        block_on(Bitbucket::new(&client).pull_commit_list("t", "analytical/engine", 12)).unwrap();
    assert_eq!(
        (listed.commits.len(), listed.more),
        (1000, true),
        "bitbucket"
    );
    let script = vec![get(url(1), commits(0..3, None))];
    let client = recorded(&script);
    let listed =
        block_on(Bitbucket::new(&client).pull_commit_list("t", "analytical/engine", 12)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (3, false), "bitbucket");

    // Azure DevOps, by the token each page gives for the next.
    let commits = |range: std::ops::Range<usize>| {
        let value = list(range, |n| {
            format!(
                r#"{{"commitId":"c{n}","author":{{"name":"Ada","date":"2026-11-01T10:00:00Z"}},"comment":"Commit {n}"}}"#
            )
        });
        json(200, &format!(r#"{{"value":{value}}}"#))
    };
    let first = format!("{AZURE}/pullRequests/22/commits?$top=100&api-version=7.1");
    let url = |page: usize| {
        if page == 1 {
            first.clone()
        } else {
            format!("{first}&continuationToken=t{page}")
        }
    };
    let script: Script = (1..=10)
        .map(|page| {
            get(
                url(page),
                with_header(
                    commits(page * 100..page * 100 + 100),
                    "x-ms-continuationtoken",
                    &format!("t{}", page + 1),
                ),
            )
        })
        .collect();
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.pull_commit_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (1000, true), "azure");
    let script = vec![get(url(1), commits(0..3))];
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let listed = block_on(azure.pull_commit_list("pat", AZURE_FULL, 22)).unwrap();
    assert_eq!((listed.commits.len(), listed.more), (3, false), "azure");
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
    assert_eq!(count_lines(""), (0, 0));
}

/// With no hunk header there is nothing to tell a line's place by: a
/// file's `---` and `+++` aren't counted, as they weren't before hunks
/// were counted by their headers.
#[test]
fn does_not_count_a_files_header_in_a_diff_without_hunk_headers() {
    assert_eq!(count_lines("--- a/x\n+++ b/x\n-gone\n+here\n kept"), (1, 1));
    assert_eq!(count_lines("--- a\n+++ b\n c"), (0, 0));
    assert_eq!(count_lines("+a\n+b\n-c"), (2, 1));
}

/// A combined diff's `@@@` doesn't say how long its hunk is, so its
/// lines run to the next hunk; or to the next file, whose header isn't
/// lines.
#[test]
fn does_not_count_the_next_files_header_in_a_combined_diff() {
    let combined = "diff --cc a.rs\nindex 1,2..3\n--- a/a.rs\n+++ b/a.rs\n@@@ -1,2 -1,2 +1,2 @@@\n- a\n -b\n++c\ndiff --cc b.rs\nindex 4,5..6\n--- a/b.rs\n+++ b/b.rs\n@@@ -1 -1 +1 @@@\n--x\n++y\n";
    assert_eq!(count_lines(combined), (2, 2));
    // The same after a hunk whose header is otherwise unreadable.
    assert_eq!(
        count_lines(
            "@@ here @@\n-a\n+b\ndiff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d"
        ),
        (2, 2)
    );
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
