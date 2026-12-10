//! Azure DevOps Services against recorded API answers, shaped like the
//! samples in Microsoft's REST 7.1 reference.

mod recorded;

use bonsai_providers::{
    AzureDevOps, CheckState, Error, FileChange, Involvement, ItemEdit, ItemKind, ItemQuery,
    ItemState, LineTarget, MergeMethod, MergeOptions, Method, NewIssue, NewPullRequest, Provider,
    ProviderKind, RepositoryQuery, Reviewer, RunInputs, StateFilter, Verdict,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

const REPO: &str = "fabrikam/Fiber%20Cloud/_apis/git/repositories/app";
const FULL: &str = "fabrikam/Fiber Cloud/app";

fn api(path: &str) -> String {
    format!("https://dev.azure.com/{REPO}{path}")
}

const ME: &str = r#"{"authenticatedUser":{"id":"d6245f20-2af8-44f4-9451-8107cb2767db","descriptor":"Microsoft.IdentityModel.Claims.ClaimsIdentity;ada@fabrikam.com","providerDisplayName":"Ada Lovelace","isActive":true,"properties":{"Account":{"$type":"System.String","$value":"ada@fabrikam.com"}}},"instanceId":"e22ddea7-989e-455d-b46a-67e991b04714","deploymentType":"hosted"}"#;

fn pull(id: u64, title: &str, status: &str, draft: bool) -> String {
    format!(
        r#"{{"repository":{{"id":"3411ebc1-d5aa-464f-9615-0b527bc66719","name":"app","project":{{"id":"a7573007","name":"Fiber Cloud"}}}},"pullRequestId":{id},"codeReviewId":{id},"status":"{status}","isDraft":{draft},"createdBy":{{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com","imageUrl":"https://dev.azure.com/fabrikam/_api/_common/identityImage?id=d6245f20"}},"creationDate":"2026-11-01T16:28:08.8900118Z","title":"{title}","description":"Adding a new feature","sourceRefName":"refs/heads/npaulk/my_work","targetRefName":"refs/heads/main","mergeStatus":"succeeded","lastMergeSourceCommit":{{"commitId":"ae875f124fe5c625664fae12af26cc294ed1575f"}},"reviewers":[{{"vote":10,"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"}},{{"vote":0,"id":"19d9411e","displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"}}],"labels":[{{"id":"1","name":"backend","active":true}}],"url":"https://dev.azure.com/fabrikam/_apis/git/repositories/3411ebc1/pullRequests/{id}","supportsIterations":true}}"#
    )
}

#[test]
fn signs_in_and_lists_the_organizations_repositories() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/connectionData",
            json(200, ME),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/git/repositories?api-version=7.1",
            json(
                200,
                r#"{"count":3,"value":[{"id":"5febef5a","name":"AnotherRepository","project":{"id":"6ce954b1","name":"Fabrikam-Fiber-Git","state":"wellFormed","visibility":"private"},"remoteUrl":"https://fabrikam@dev.azure.com/fabrikam/Fabrikam-Fiber-Git/_git/AnotherRepository","sshUrl":"git@ssh.dev.azure.com:v3/fabrikam/Fabrikam-Fiber-Git/AnotherRepository","webUrl":"https://dev.azure.com/fabrikam/Fabrikam-Fiber-Git/_git/AnotherRepository"},{"id":"278d5cd2","name":"Fabrikam-Fiber-Git","project":{"id":"6ce954b1","name":"Fabrikam-Fiber-Git","state":"wellFormed","visibility":"public"},"defaultBranch":"refs/heads/master","remoteUrl":"https://dev.azure.com/fabrikam/_git/Fabrikam-Fiber-Git"},{"id":"66efb083","name":"Old","project":{"id":"281f9a5b","name":"TestGit"},"isDisabled":true}]}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/Fabrikam");
    let account = block_on(azure.current_user("pat")).unwrap();
    assert_eq!(account.kind, ProviderKind::AzureDevOps);
    assert_eq!(account.host, "dev.azure.com");
    assert_eq!(account.api_url, "https://dev.azure.com/fabrikam");
    assert_eq!(account.username, "ada@fabrikam.com");
    assert_eq!(account.display_name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(azure.git_username(&account), "fabrikam");
    // Basic auth with an empty user name: base64(":pat").
    assert_eq!(
        client.requests()[0].header_value("Authorization"),
        Some("Basic OnBhdA==")
    );

    let page = block_on(azure.repositories(
        "pat",
        &RepositoryQuery {
            search: "fiber".into(),
            cursor: None,
        },
    ))
    .unwrap();
    let names: Vec<_> = page.items.iter().map(|r| r.full_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "fabrikam/Fabrikam-Fiber-Git/AnotherRepository",
            "fabrikam/Fabrikam-Fiber-Git/Fabrikam-Fiber-Git"
        ]
    );
    assert!(page.items[0].private);
    assert!(!page.items[1].private);
    assert_eq!(page.items[1].default_branch.as_deref(), Some("master"));
    assert_eq!(
        page.items[1].web_url,
        "https://dev.azure.com/fabrikam/Fabrikam-Fiber-Git/_git/Fabrikam-Fiber-Git"
    );
    assert_eq!(page.next, None);
    assert!(client.finished());
}

#[test]
fn needs_an_organization_and_a_token_it_takes() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/_apis/connectionData",
        json(203, "<html>Sign in</html>"),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert!(matches!(
        block_on(azure.current_user("bad")),
        Err(Error::Unauthorized(_))
    ));
    // Azure DevOps answers a request it can't place as Anonymous.
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/_apis/connectionData",
        json(
            200,
            r#"{"authenticatedUser":{"id":"aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa","providerDisplayName":"Anonymous","properties":{"Account":{"$type":"System.String","$value":"Anonymous"}}}}"#,
        ),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert!(matches!(
        block_on(azure.current_user("bad")),
        Err(Error::Unauthorized(_))
    ));
    let bare = AzureDevOps::new(&client, "dev.azure.com");
    assert!(matches!(
        block_on(bare.repositories("pat", &RepositoryQuery::default())),
        Err(Error::Rejected(_))
    ));
}

#[test]
fn lists_pull_requests_by_state() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            &api("/pullrequests?searchCriteria.status=active&$top=50&$skip=0&api-version=7.1"),
            json(
                200,
                &format!(
                    r#"{{"value":[{},{}],"count":2}}"#,
                    pull(22, "A new feature", "active", false),
                    pull(21, "Tabs", "active", true)
                ),
            ),
        ),
        (
            Method::Get,
            &api("/pullrequests?searchCriteria.status=all&$top=50&$skip=0&api-version=7.1"),
            json(
                200,
                &format!(
                    r#"{{"value":[{},{},{}],"count":3}}"#,
                    pull(22, "A new feature", "active", false),
                    pull(20, "Done", "completed", false),
                    pull(19, "Dropped", "abandoned", false)
                ),
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let open = block_on(azure.pull_requests("pat", FULL, &ItemQuery::default())).unwrap();
    let first = &open.items[0];
    assert_eq!(first.number, 22);
    assert_eq!(first.state, ItemState::Open);
    assert_eq!(open.items[1].state, ItemState::Draft);
    assert_eq!(first.head, "npaulk/my_work");
    assert_eq!(first.base, "main");
    assert_eq!(
        first.head_sha.as_deref(),
        Some("ae875f124fe5c625664fae12af26cc294ed1575f")
    );
    assert_eq!(first.author.name(), "Normal Paulk");
    assert_eq!(first.reviewers, [Reviewer::from("mcleod@fabrikam.com")]);
    assert_eq!(first.labels[0].name, "backend");
    assert_eq!(
        first.web_url,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app/pullrequest/22"
    );
    assert_eq!(open.next, None);

    let closed = block_on(azure.pull_requests(
        "pat",
        FULL,
        &ItemQuery {
            state: StateFilter::Closed,
            cursor: None,
            search: None,
        },
    ))
    .unwrap();
    let states: Vec<_> = closed.items.iter().map(|p| p.state).collect();
    assert_eq!(states, [ItemState::Merged, ItemState::Closed]);
    assert!(client.finished());
}

const THREADS: &str = r#"{"value":[
 {"id":146,"publishedDate":"2026-11-01T16:30:41.123Z","comments":[{"id":1,"parentCommentId":0,"author":{"id":"41113706","displayName":"[DefaultCollection]\\Project Collection Service Accounts","isContainer":true},"content":"The pull request is mergable.","publishedDate":"2026-11-01T16:30:41.123Z","commentType":"system"}],"threadContext":null,"properties":{},"isDeleted":false},
 {"id":147,"publishedDate":"2026-11-01T16:30:48.91Z","comments":[{"id":1,"parentCommentId":0,"author":{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},"content":"This new feature looks good!","publishedDate":"2026-11-01T16:30:48.91Z","commentType":"text","usersLiked":[]}],"status":"active","threadContext":null,"isDeleted":false},
 {"id":148,"publishedDate":"2026-11-01T16:30:50.083Z","comments":[{"id":1,"parentCommentId":0,"author":{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},"content":"Should we add a comment about what this value means?","publishedDate":"2026-11-01T16:30:50.083Z","commentType":"text"},{"id":2,"parentCommentId":1,"author":{"id":"d6245f20","displayName":"Normal Paulk"},"publishedDate":"2026-11-01T16:30:51.383Z","isDeleted":true,"commentType":"text"}],"status":"fixed","threadContext":{"filePath":"/src/new_feature.cpp","rightFileStart":{"line":5,"offset":1},"rightFileEnd":{"line":5,"offset":13}},"isDeleted":false}
],"count":3}"#;

#[test]
fn reads_the_conversation_and_line_comments_from_threads() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            &api("/pullRequests/22/threads?api-version=7.1"),
            json(200, THREADS),
        ),
        // The diff's threads are asked for where they are in the latest
        // iteration.
        (
            Method::Get,
            &api("/pullRequests/22/iterations?api-version=7.1"),
            json(200, ITERATIONS),
        ),
        (
            Method::Get,
            &api("/pullRequests/22/threads?$iteration=2&$baseIteration=0&api-version=7.1"),
            json(200, THREADS),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let comments = block_on(azure.comments("pat", FULL, ItemKind::PullRequest, 22)).unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "This new feature looks good!");
    assert_eq!(comments[0].author.username, "paulk@fabrikam.com");
    assert_eq!(comments[0].id, "147/1");

    let lines = block_on(azure.line_comments("pat", FULL, 22)).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].path, "src/new_feature.cpp");
    assert_eq!(lines[0].line, Some(5));
    assert_eq!(lines[0].start_line, None);
    assert_eq!(lines[0].thread, "148");
    assert!(lines[0].resolved);
    assert!(client.finished());
}

#[test]
fn comments_reviews_and_resolves() {
    let thread = r#"{"id":149,"publishedDate":"2026-11-02T10:00:00Z","comments":[{"id":1,"parentCommentId":0,"author":{"displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"},"content":"Rename this?","publishedDate":"2026-11-02T10:00:00Z","commentType":"text"}],"status":"active","threadContext":{"filePath":"/src/a.rs","rightFileStart":{"line":7,"offset":1},"rightFileEnd":{"line":7,"offset":1}},"isDeleted":false}"#;
    let client = Recorded::new(vec![
        (
            Method::Get,
            &api("/pullRequests/22/iterations?api-version=7.1"),
            json(200, ITERATIONS),
        ),
        (
            Method::Get,
            &api("/pullRequests/22/iterations/2/changes?$top=100&api-version=7.1"),
            json(
                200,
                r#"{"changeEntries":[{"changeTrackingId":4,"changeId":1,"item":{"objectId":"e21e56d1","path":"/new_feature.cpp"},"changeType":"add"},{"changeTrackingId":5,"changeId":2,"item":{"objectId":"5ec0f71f","originalObjectId":"ff93e64a","path":"/src/a.rs"},"changeType":"edit"}]}"#,
            ),
        ),
        (
            Method::Post,
            &api("/pullRequests/22/threads?api-version=7.1"),
            json(200, thread),
        ),
        (
            Method::Post,
            &api("/pullRequests/22/threads/149/comments?api-version=7.1"),
            json(
                200,
                r#"{"id":2,"parentCommentId":1,"author":{"displayName":"Ada Lovelace"},"content":"Good idea","publishedDate":"2026-11-02T10:01:00Z","commentType":"text"}"#,
            ),
        ),
        (
            Method::Patch,
            &api("/pullRequests/22/threads/149?api-version=7.1"),
            json(200, thread),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/connectionData",
            json(200, ME),
        ),
        (
            Method::Put,
            &api("/pullRequests/22/reviewers/d6245f20-2af8-44f4-9451-8107cb2767db?api-version=7.1"),
            json(
                200,
                r#"{"vote":-5,"id":"d6245f20-2af8-44f4-9451-8107cb2767db"}"#,
            ),
        ),
        (
            Method::Post,
            &api("/pullRequests/22/threads?api-version=7.1"),
            json(200, thread),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let target = LineTarget {
        path: "src/a.rs".into(),
        old_path: None,
        old_line: None,
        new_line: Some(7),
        start: None,
    };
    let added =
        block_on(azure.add_line_comment("pat", FULL, 22, "abc", &target, "Rename this?")).unwrap();
    assert_eq!(added.thread, "149");
    assert_eq!(added.line, Some(7));
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    assert_eq!(sent["threadContext"]["filePath"], "/src/a.rs");
    assert_eq!(sent["threadContext"]["rightFileStart"]["line"], 7);
    assert_eq!(sent["comments"][0]["commentType"], 1);
    // Made on the diff of the latest iteration against the commit the
    // branches share (an iteration compared with itself), on the change
    // the file is in it: what Azure DevOps follows the thread by.
    assert_eq!(
        sent["pullRequestThreadContext"],
        serde_json::json!({
            "changeTrackingId": 5,
            "iterationContext": {"firstComparingIteration": 2, "secondComparingIteration": 2},
        })
    );

    let reply = block_on(azure.reply_to_thread("pat", FULL, 22, "149", "Good idea")).unwrap();
    assert_eq!(reply.id, "149/2");
    block_on(azure.set_thread_resolved("pat", FULL, 22, "149", true)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[4].body).unwrap();
    assert_eq!(sent["status"], "fixed");

    block_on(azure.review("pat", FULL, 22, Verdict::RequestChanges, "Needs tests")).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[6].body).unwrap();
    assert_eq!(sent["vote"], -5);
    // A review's words are a thread on no file, and say nothing of a diff.
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[7].body).unwrap();
    assert_eq!(sent.get("pullRequestThreadContext"), None);
    assert_eq!(sent.get("threadContext"), None);
    assert!(client.finished());
}

#[test]
fn opens_completes_and_abandons() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            &api("/pullrequests?api-version=7.1"),
            json(200, &pull(23, "Tabs", "active", true)),
        ),
        (
            Method::Get,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &pull(23, "Tabs", "active", false)),
        ),
        (
            Method::Patch,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &pull(23, "Tabs", "completed", false)),
        ),
        (
            Method::Patch,
            &api("/pullRequests/24?api-version=7.1"),
            json(200, &pull(24, "Other", "abandoned", false)),
        ),
        (
            Method::Get,
            &api("/pullRequests/25?api-version=7.1"),
            json(200, &pull(25, "Clash", "active", false)),
        ),
        (
            Method::Patch,
            &api("/pullRequests/25?api-version=7.1"),
            json(
                200,
                &pull(25, "Clash", "active", false).replace(
                    r#""mergeStatus":"succeeded""#,
                    r#""mergeStatus":"conflicts","mergeFailureMessage":"The merge has conflicts.""#,
                ),
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let new = NewPullRequest {
        title: "Tabs".into(),
        body: "Adds tabs".into(),
        head: "feature/tabs".into(),
        head_repo: None,
        base: "main".into(),
        draft: true,
    };
    let created = block_on(azure.create_pull_request("pat", FULL, &new)).unwrap();
    assert_eq!(created.state, ItemState::Draft);
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[0].body).unwrap();
    assert_eq!(sent["sourceRefName"], "refs/heads/feature/tabs");
    assert_eq!(sent["targetRefName"], "refs/heads/main");
    assert_eq!(sent["isDraft"], true);

    block_on(azure.merge_pull_request("pat", FULL, 23, &MergeOptions::new(MergeMethod::Squash)))
        .unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    assert_eq!(sent["status"], "completed");
    assert_eq!(sent["completionOptions"]["mergeStrategy"], "squash");
    assert_eq!(
        sent["lastMergeSourceCommit"]["commitId"],
        "ae875f124fe5c625664fae12af26cc294ed1575f"
    );

    block_on(azure.set_open("pat", FULL, ItemKind::PullRequest, 24, false)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[3].body).unwrap();
    assert_eq!(sent["status"], "abandoned");

    assert_eq!(
        block_on(azure.merge_pull_request("pat", FULL, 25, &MergeOptions::new(MergeMethod::Merge))),
        Err(Error::Rejected("The merge has conflicts.".into()))
    );
    assert!(client.finished());
}

/// A blob's bytes, as `$format=octetStream` answers.
fn blob(text: &str) -> bonsai_providers::Response {
    bonsai_providers::Response {
        status: 200,
        headers: vec![("Content-Type".into(), "application/octet-stream".into())],
        body: text.as_bytes().to_vec(),
    }
}

fn blob_url(id: &str) -> String {
    api(&format!("/blobs/{id}?$format=octetStream&api-version=7.1"))
}

/// Pull request 22's iterations: what was first pushed, and one push
/// since.
const ITERATIONS: &str = r#"{"value":[{"id":1,"sourceRefCommit":{"commitId":"aaa"}},{"id":2,"sourceRefCommit":{"commitId":"bbb"},"commonRefCommit":{"commitId":"000"}}],"count":2}"#;

/// The iterations of pull request 22, and what its latest changes.
fn iterations_and_changes(changes: &str) -> Vec<(Method, String, bonsai_providers::Response)> {
    vec![
        (
            Method::Get,
            api("/pullRequests/22/iterations?api-version=7.1"),
            json(200, ITERATIONS),
        ),
        (
            Method::Get,
            api("/pullRequests/22/iterations/2/changes?$top=100&api-version=7.1"),
            json(200, changes),
        ),
    ]
}

fn recorded(script: &[(Method, String, bonsai_providers::Response)]) -> Recorded {
    Recorded::new(
        script
            .iter()
            .map(|(method, url, response)| (*method, url.as_str(), response.clone()))
            .collect(),
    )
}

#[test]
fn reads_changed_files_and_commits() {
    // The list of changes has no hunks: each file's lines are made from
    // its blob before and its blob after.
    let mut script = iterations_and_changes(
        r#"{"changeEntries":[{"changeTrackingId":1,"changeId":1,"item":{"objectId":"e21e56d1","path":"/new_feature.cpp"},"changeType":"add"},{"changeTrackingId":2,"changeId":2,"item":{"objectId":"5ec0f71f","originalObjectId":"ff93e64a","path":"/src/b.rs"},"changeType":"edit, rename","originalPath":"/src/a.rs"},{"changeTrackingId":3,"changeId":3,"item":{"originalObjectId":"0a1b2c3d","path":"/old.txt"},"changeType":"delete"},{"changeTrackingId":4,"changeId":4,"item":{"objectId":"77777777","originalObjectId":"77777777","path":"/moved.txt"},"changeType":"rename","originalPath":"/here.txt"}]}"#,
    );
    script.extend([
        (
            Method::Get,
            blob_url("e21e56d1"),
            blob("int main() {\n}\n"),
        ),
        (
            Method::Get,
            blob_url("ff93e64a"),
            blob("one\ntwo\nthree\n"),
        ),
        (Method::Get, blob_url("5ec0f71f"), blob("one\n2\nthree\n")),
        (Method::Get, blob_url("0a1b2c3d"), blob("gone\n")),
        (
            Method::Get,
            api("/pullRequests/22/commits?$top=100&api-version=7.1"),
            json(
                200,
                r#"{"value":[{"commitId":"bbb","author":{"name":"Normal Paulk","email":"paulk@fabrikam.com","date":"2026-11-02T10:00:00Z"},"comment":"Second\n\nbody"},{"commitId":"aaa","author":{"name":"Normal Paulk","date":"2026-11-01T10:00:00Z"},"comment":"First"}],"count":2}"#,
            ),
        ),
    ]);
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let files = block_on(azure.changed_files("pat", FULL, 22)).unwrap();
    let summary: Vec<_> = files
        .iter()
        .map(|f| (f.path.as_str(), f.change, f.old_path.as_deref()))
        .collect();
    assert_eq!(
        summary,
        [
            ("new_feature.cpp", FileChange::Added, None),
            ("src/b.rs", FileChange::Renamed, Some("src/a.rs")),
            ("old.txt", FileChange::Removed, None),
            ("moved.txt", FileChange::Renamed, Some("here.txt")),
        ]
    );
    let lines: Vec<_> = files
        .iter()
        .map(|f| (f.patch.as_deref(), f.additions, f.deletions))
        .collect();
    assert_eq!(
        lines,
        [
            (Some("@@ -0,0 +1,2 @@\n+int main() {\n+}"), 2, 0),
            (Some("@@ -1,3 +1,3 @@\n one\n-two\n+2\n three"), 1, 1),
            (Some("@@ -1,1 +0,0 @@\n-gone"), 0, 1),
            // Moved alone: the same blob, which isn't read.
            (None, 0, 0),
        ]
    );
    // A blob is asked for as bytes, with the token.
    let asked = &client.requests()[2];
    assert_eq!(header(asked, "Accept"), Some("application/octet-stream"));
    assert!(header(asked, "Authorization").is_some());
    let commits = block_on(azure.pull_commits("pat", FULL, 22)).unwrap();
    assert_eq!(commits[0].sha, "aaa");
    assert_eq!(commits[1].title, "Second");
    assert_eq!(
        commits[1].web_url.as_deref(),
        Some("https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app/commit/bbb")
    );
    assert!(client.finished());
}

fn header<'a>(request: &'a bonsai_providers::Request, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Hunks made once aren't made again: a blob's id is its content's, and
/// the files are read on every refresh.
#[test]
fn reads_a_files_blobs_once() {
    let changes = r#"{"changeEntries":[{"changeTrackingId":1,"changeId":1,"item":{"objectId":"0nce0002","originalObjectId":"0nce0001","path":"/src/a.rs"},"changeType":"edit"}]}"#;
    let mut script = iterations_and_changes(changes);
    script.extend([
        (Method::Get, blob_url("0nce0001"), blob("a\nb\n")),
        (Method::Get, blob_url("0nce0002"), blob("a\nc\n")),
    ]);
    script.extend(iterations_and_changes(changes));
    let client = recorded(&script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let first = block_on(azure.changed_files("pat", FULL, 22)).unwrap();
    assert_eq!(
        first[0].patch.as_deref(),
        Some("@@ -1,2 +1,2 @@\n a\n-b\n+c")
    );
    let again = block_on(AzureDevOps::new(&client, "dev.azure.com").changed_files("pat", FULL, 22))
        .unwrap();
    assert_eq!(again, first);
    assert!(client.finished());
}

/// A file whose lines can't be had still lists: one the server won't give
/// a blob of, a binary one, and one with no blob named for it.
#[test]
fn lists_a_file_without_lines_when_it_has_none_to_show() {
    let mut script = iterations_and_changes(
        r#"{"changeEntries":[{"changeTrackingId":1,"changeId":1,"item":{"objectId":"n0ne0002","originalObjectId":"n0ne0001","path":"/src/a.rs"},"changeType":"edit"},{"changeTrackingId":2,"changeId":2,"item":{"objectId":"n0ne0004","originalObjectId":"n0ne0003","path":"/logo.png"},"changeType":"edit"},{"changeTrackingId":3,"changeId":3,"item":{"path":"/src/c.rs"},"changeType":"edit"},{"changeTrackingId":4,"changeId":4,"item":{"objectId":"n0ne0005","path":"/vendor/lib","gitObjectType":"commit"},"changeType":"add"}]}"#,
    );
    script.extend([
        (
            Method::Get,
            blob_url("n0ne0001"),
            json(
                404,
                r#"{"message":"TF401174: The item could not be found."}"#,
            ),
        ),
        (Method::Get, blob_url("n0ne0002"), blob("a\n")),
        (Method::Get, blob_url("n0ne0003"), blob("\u{89}PNG\0\0")),
        (Method::Get, blob_url("n0ne0004"), blob("\u{89}PNG\0\u{1}")),
    ]);
    let client = recorded(&script);
    let files = block_on(AzureDevOps::new(&client, "dev.azure.com").changed_files("pat", FULL, 22))
        .unwrap();
    let shown: Vec<_> = files
        .iter()
        .map(|f| (f.path.as_str(), f.patch.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [
            ("src/a.rs", None),
            ("logo.png", None),
            ("src/c.rs", None),
            ("vendor/lib", None),
        ]
    );
    assert!(client.finished());
}

/// A server that didn't answer for a blob hasn't said the file has no
/// lines: the read fails, to be made again.
#[test]
fn a_blob_that_wasnt_answered_fails_the_files() {
    for status in [0, 503] {
        let mut script = iterations_and_changes(
            r#"{"changeEntries":[{"changeTrackingId":1,"changeId":1,"item":{"objectId":"d0wn0002","originalObjectId":"d0wn0001","path":"/src/a.rs"},"changeType":"edit"}]}"#,
        );
        script.extend([
            (
                Method::Get,
                blob_url("d0wn0001"),
                if status == 0 {
                    recorded::unreachable()
                } else {
                    json(status, "{}")
                },
            ),
            (Method::Get, blob_url("d0wn0002"), blob("a\n")),
        ]);
        let client = recorded(&script);
        let files =
            block_on(AzureDevOps::new(&client, "dev.azure.com").changed_files("pat", FULL, 22));
        assert!(files.is_err(), "{status}: {files:?}");
    }
}

const REPO_BODY: &str = r#"{"id":"3411ebc1-d5aa-464f-9615-0b527bc66719","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"},"defaultBranch":"refs/heads/main","remoteUrl":"https://fabrikam@dev.azure.com/fabrikam/Fiber%20Cloud/_git/app"}"#;

const BUILDS: &str = r#"{"count":2,"value":[
 {"id":301,"buildNumber":"20261102.2","status":"inProgress","queueTime":"2026-11-02T10:00:00Z","sourceBranch":"refs/heads/main","sourceVersion":"bbb","definition":{"id":7,"name":"CI"},"reason":"individualCI","requestedFor":{"displayName":"Normal Paulk"},"triggerInfo":{"ci.message":"Second\n\nbody"},"_links":{"web":{"href":"https://dev.azure.com/fabrikam/a7573007/_build/results?buildId=301"}}},
 {"id":300,"buildNumber":"20261102.1","status":"completed","result":"failed","queueTime":"2026-11-02T09:00:00Z","sourceBranch":"refs/heads/main","sourceVersion":"aaa","definition":{"id":7,"name":"CI"},"reason":"manual"}
]}"#;

#[test]
fn reads_pipelines_as_runs_jobs_and_logs() {
    let builds = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds";
    let list = format!(
        "{builds}?repositoryId=3411ebc1-d5aa-464f-9615-0b527bc66719&repositoryType=TfsGit&queryOrder=queueTimeDescending&$top=30&branchName=refs%2Fheads%2Fmain&api-version=7.1"
    );
    let checks = format!(
        "{builds}?repositoryId=3411ebc1-d5aa-464f-9615-0b527bc66719&repositoryType=TfsGit&queryOrder=queueTimeDescending&$top=50&api-version=7.1"
    );
    let client = Recorded::new(vec![
        (Method::Get, &api("?api-version=7.1"), json(200, REPO_BODY)),
        (Method::Get, &list, json(200, BUILDS)),
        (
            Method::Get,
            &format!("{builds}/300/timeline?api-version=7.1"),
            json(
                200,
                r#"{"id":"8f2e","changeId":12,"records":[{"id":"r2","parentId":"s1","type":"Job","name":"Test","state":"completed","result":"failed","order":2,"log":{"id":9,"type":"Container","url":"x"}},{"id":"r1","parentId":"s1","type":"Job","name":"Build","state":"completed","result":"succeeded","order":1,"log":{"id":5}},{"id":"t1","parentId":"r1","type":"Task","name":"Checkout","state":"completed","result":"succeeded","order":1}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{builds}/300/logs/9?api-version=7.1"),
            bonsai_providers::Response {
                status: 200,
                headers: vec![("Content-Type".into(), "text/plain".into())],
                body: b"2026-11-02T09:01:00Z ##[error]Tests failed".to_vec(),
            },
        ),
        (Method::Get, &api("?api-version=7.1"), json(200, REPO_BODY)),
        (Method::Get, &checks, json(200, BUILDS)),
        (
            Method::Patch,
            &format!("{builds}/300?retry=true&api-version=7.1"),
            json(200, "{}"),
        ),
        (
            Method::Patch,
            &format!("{builds}/301?api-version=7.1"),
            json(200, "{}"),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_list_runs());
    let runs = block_on(azure.ci_runs("pat", FULL, Some("main"))).unwrap();
    assert_eq!(runs[0].id, 301);
    assert_eq!(runs[0].title, "Second");
    assert_eq!(runs[0].state, CheckState::Pending);
    assert_eq!(runs[0].branch, "main");
    assert_eq!(runs[0].actor.as_deref(), Some("Normal Paulk"));
    assert_eq!(runs[1].state, CheckState::Failure);
    assert_eq!(runs[1].title, "20261102.1");
    assert_eq!(
        runs[1].url,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_build/results?buildId=300"
    );

    let jobs = block_on(azure.ci_run_jobs("pat", FULL, 300)).unwrap();
    let names: Vec<_> = jobs.iter().map(|j| (j.name.as_str(), j.state)).collect();
    assert_eq!(
        names,
        [
            ("Build", CheckState::Success),
            ("Test", CheckState::Failure)
        ]
    );
    assert_eq!(jobs[1].job.as_deref(), Some("9"));
    let log = block_on(azure.ci_job_log("pat", FULL, 300, "9")).unwrap();
    assert!(log.contains("Tests failed"));
    assert_eq!(
        client.requests()[3].header_value("Accept"),
        Some("text/plain")
    );

    let checks = block_on(azure.checks("pat", FULL, "aaa")).unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].name, "CI");
    assert_eq!(checks[0].state, CheckState::Failure);

    block_on(azure.rerun_ci_run("pat", FULL, 300, true)).unwrap();
    block_on(azure.cancel_ci_run("pat", FULL, 301)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[7].body).unwrap();
    assert_eq!(sent["status"], "cancelling");
    assert!(client.finished());
}

#[test]
fn reads_a_pull_requests_checks_from_its_merge_builds_and_statuses() {
    let builds = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds";
    let query = "repositoryId=3411ebc1-d5aa-464f-9615-0b527bc66719&repositoryType=TfsGit&queryOrder=queueTimeDescending&$top=50";
    let merge = format!("{builds}?{query}&branchName=refs%2Fpull%2F22%2Fmerge&api-version=7.1");
    let all = format!("{builds}?{query}&api-version=7.1");
    // Two runs of the pull request's validation build, newest first, on
    // merge commits that aren't its head.
    let merge_builds = r#"{"count":2,"value":[
 {"id":411,"status":"completed","result":"succeeded","sourceBranch":"refs/pull/22/merge","sourceVersion":"m2","definition":{"id":9,"name":"PR validation"}},
 {"id":410,"status":"completed","result":"failed","sourceBranch":"refs/pull/22/merge","sourceVersion":"m1","definition":{"id":9,"name":"PR validation"}}
]}"#;
    let head_builds = r#"{"count":2,"value":[
 {"id":402,"status":"inProgress","sourceBranch":"refs/heads/npaulk/my_work","sourceVersion":"ae875f1","definition":{"id":7,"name":"CI"}},
 {"id":401,"status":"completed","result":"succeeded","sourceBranch":"refs/heads/main","sourceVersion":"other","definition":{"id":8,"name":"Nightly"}}
]}"#;
    let statuses = r#"{"value":[
 {"id":1,"state":"pending","description":"Scanning","context":{"name":"scan","genre":"security"},"creationDate":"2026-11-02T10:00:00Z","targetUrl":"https://scan.example.com/1"},
 {"id":2,"state":"failed","description":"Found one","context":{"name":"scan","genre":"security"},"creationDate":"2026-11-02T10:05:00Z","targetUrl":"https://scan.example.com/2"},
 {"id":3,"state":"succeeded","context":{"name":"docs"}}
],"count":3}"#;
    let client = Recorded::new(vec![
        (Method::Get, &api("?api-version=7.1"), json(200, REPO_BODY)),
        (Method::Get, &merge, json(200, merge_builds)),
        (Method::Get, &all, json(200, head_builds)),
        (
            Method::Get,
            &api("/pullRequests/22/statuses?api-version=7.1"),
            json(200, statuses),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let checks = block_on(azure.pull_checks("pat", FULL, 22, "ae875f1")).unwrap();
    let got: Vec<_> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.state, c.url.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            (
                "CI",
                CheckState::Pending,
                Some("https://dev.azure.com/fabrikam/Fiber%20Cloud/_build/results?buildId=402")
            ),
            (
                "PR validation",
                CheckState::Success,
                Some("https://dev.azure.com/fabrikam/Fiber%20Cloud/_build/results?buildId=411")
            ),
            ("docs", CheckState::Success, None),
            (
                "security/scan",
                CheckState::Failure,
                Some("https://scan.example.com/2")
            ),
        ]
    );
    assert!(client.finished());
}

const PROJECT: &str = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis";

/// The project's types: Basic's Issue and Task, and a disabled Epic.
const TYPES: &str = r#"{"count":3,"value":[
 {"name":"Issue","referenceName":"Microsoft.VSTS.WorkItemTypes.Issue","isDisabled":false,"states":[{"name":"To Do","color":"b2b2b2","category":"Proposed"},{"name":"Doing","color":"007acc","category":"InProgress"},{"name":"Done","color":"339933","category":"Completed"}]},
 {"name":"Task","referenceName":"Microsoft.VSTS.WorkItemTypes.Task","isDisabled":false,"states":[{"name":"To Do","color":"b2b2b2","category":"Proposed"},{"name":"Done","color":"339933","category":"Completed"},{"name":"Removed","color":"ffffff","category":"Removed"}]},
 {"name":"Epic","referenceName":"Microsoft.VSTS.WorkItemTypes.Epic","isDisabled":true,"states":[{"name":"Shelved","color":"ffffff","category":"Completed"}]}
]}"#;

fn work_item(id: u64, title: &str, state: &str, kind: &str) -> String {
    format!(
        r#"{{"id":{id},"rev":3,"fields":{{"System.Id":{id},"System.WorkItemType":"{kind}","System.State":"{state}","System.Title":"{title}","System.CreatedDate":"2026-11-0{id}T09:00:00Z","System.ChangedDate":"2026-11-1{id}T09:00:00Z","System.CommentCount":2,"System.Tags":"auth; mobile","System.CreatedBy":{{"displayName":"Jamal Hartnett","uniqueName":"fabrikamfiber4@hotmail.com","imageUrl":"https://dev.azure.com/fabrikam/_api/_common/identityImage?id=d291b0c4"}},"System.AssignedTo":{{"displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"}},"System.Description":"<div>Sign-in loops on <b>iOS</b>.</div>"}},"url":"https://dev.azure.com/fabrikam/_apis/wit/workItems/{id}"}}"#
    )
}

#[test]
fn reads_work_items_as_issues() {
    let wiql = format!("{PROJECT}/wit/wiql?$top=200&api-version=7.1");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitemtypes?api-version=7.1"),
            json(200, TYPES),
        ),
        (
            Method::Post,
            &wiql,
            json(
                200,
                r#"{"queryType":"flat","queryResultType":"workItem","asOf":"2026-11-20T10:00:00Z","workItems":[{"id":2,"url":"x"},{"id":1,"url":"x"},{"id":3,"url":"x"}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitems?ids=2,1,3&errorPolicy=omit&api-version=7.1"),
            // Not in the query's order, and 3 since deleted.
            json(
                200,
                &format!(
                    r#"{{"count":3,"value":[{},{},null]}}"#,
                    work_item(1, "Sign-in loops", "Doing", "Issue"),
                    work_item(2, "Cache avatars", "To Do", "Task")
                ),
            ),
        ),
        (
            Method::Get,
            &format!(
                "{PROJECT}/wit/workItems/1/comments?$top=100&order=asc&api-version=7.1-preview.4"
            ),
            json(
                200,
                r#"{"totalCount":3,"count":3,"comments":[
 {"workItemId":1,"commentId":50,"version":1,"text":"Seen on <b>2.1</b> too.<br>Logs attached.","createdBy":{"displayName":"Jamal Hartnett","uniqueName":"fabrikamfiber4@hotmail.com"},"createdDate":"2026-11-03T10:00:00Z","isDeleted":false,"format":"html"},
 {"workItemId":1,"id":51,"version":1,"text":"Fixed in **#22**","createdBy":{"displayName":"Ada Lovelace"},"createdDate":"2026-11-04T10:00:00Z","isDeleted":false,"format":"markdown"},
 {"workItemId":1,"commentId":49,"text":"gone","createdDate":"2026-11-02T10:00:00Z","isDeleted":true}
]}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.has_issues());
    let page = block_on(azure.issues("pat", FULL, &ItemQuery::default())).unwrap();
    assert_eq!(page.next, None);
    let numbers: Vec<_> = page.items.iter().map(|i| i.number).collect();
    assert_eq!(numbers, [2, 1]);
    let issue = &page.items[1];
    assert_eq!(issue.title, "Sign-in loops");
    assert_eq!(issue.body, "Sign-in loops on iOS.");
    assert_eq!(issue.state, ItemState::Open);
    assert_eq!(issue.author.display_name.as_deref(), Some("Jamal Hartnett"));
    assert_eq!(issue.assignees, ["ada@fabrikam.com"]);
    assert_eq!(issue.comments, Some(2));
    let labels: Vec<_> = issue.labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(labels, ["auth", "mobile"]);
    assert_eq!(issue.kinds, ["Issue", "Doing"]);
    assert_eq!(
        issue.web_url,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_workitems/edit/1"
    );
    // Open leaves out the states that end a work item, by their category.
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    let query = sent["query"].as_str().unwrap();
    assert!(
        query.contains("[System.State] NOT IN ('Done', 'Removed')"),
        "{query}"
    );
    assert!(query.contains("NOT IN GROUP 'Microsoft.HiddenCategory'"));

    let comments = block_on(azure.comments("pat", FULL, ItemKind::Issue, 1)).unwrap();
    let got: Vec<_> = comments
        .iter()
        .map(|c| (c.id.as_str(), c.body.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("50", "Seen on 2.1 too.\nLogs attached."),
            ("51", "Fixed in **#22**")
        ]
    );
    assert!(client.finished());
}

#[test]
fn lists_work_items_where_the_hidden_category_is_refused() {
    let wiql = format!("{PROJECT}/wit/wiql?$top=200&api-version=7.1");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitemtypes?api-version=7.1"),
            json(200, TYPES),
        ),
        (
            Method::Post,
            &wiql,
            json(
                400,
                r#"{"message":"VS402337: The category 'Microsoft.HiddenCategory' does not exist."}"#,
            ),
        ),
        (
            Method::Post,
            &wiql,
            json(200, r#"{"workItems":[{"id":1}]}"#),
        ),
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitems?ids=1&errorPolicy=omit&api-version=7.1"),
            json(
                200,
                &format!(
                    r#"{{"value":[{}]}}"#,
                    work_item(1, "Sign-in loops", "Doing", "Issue")
                ),
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let page = block_on(azure.issues("pat", FULL, &ItemQuery::default())).unwrap();
    assert_eq!(page.items.len(), 1);
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    let query = sent["query"].as_str().unwrap();
    assert!(!query.contains("IN GROUP"), "{query}");
    assert!(
        query.contains("@project AND [System.State] NOT IN ('Done', 'Removed') ORDER BY"),
        "{query}"
    );
    assert!(client.finished());
}

#[test]
fn pages_closed_work_items() {
    let ids: Vec<String> = (1..=60).map(|id| format!(r#"{{"id":{id}}}"#)).collect();
    let found = format!(r#"{{"workItems":[{}]}}"#, ids.join(","));
    let second: Vec<String> = (51..=60).map(|id| id.to_string()).collect();
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitemtypes?api-version=7.1"),
            json(200, TYPES),
        ),
        (
            Method::Post,
            &format!("{PROJECT}/wit/wiql?$top=200&api-version=7.1"),
            json(200, &found),
        ),
        (
            Method::Get,
            &format!(
                "{PROJECT}/wit/workitems?ids={}&errorPolicy=omit&api-version=7.1",
                second.join(",")
            ),
            json(
                200,
                &format!(
                    r#"{{"value":[{},{}]}}"#,
                    work_item(5, "Done one", "Done", "Issue"),
                    work_item(6, "Dropped", "Removed", "Task")
                )
                .replace(r#""id":5,"#, r#""id":51,"#)
                .replace(r#""id":6,"#, r#""id":52,"#),
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let query = ItemQuery {
        state: StateFilter::Closed,
        cursor: Some("50".into()),
        search: None,
    };
    let page = block_on(azure.issues("pat", FULL, &query)).unwrap();
    assert_eq!(page.next, None);
    let got: Vec<_> = page
        .items
        .iter()
        .map(|i| (i.number, i.state, i.not_planned))
        .collect();
    assert_eq!(
        got,
        [
            (51, ItemState::Closed, false),
            (52, ItemState::Closed, true)
        ]
    );
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("[System.State] IN ('Done', 'Removed')")
    );
    assert!(client.finished());
}

#[test]
fn opens_comments_on_closes_and_renames_work_items() {
    let types = format!("{PROJECT}/wit/workitemtypes?api-version=7.1");
    let item = format!("{PROJECT}/wit/workitems/7?api-version=7.1");
    let client = Recorded::new(vec![
        (Method::Get, &types, json(200, TYPES)),
        (
            Method::Post,
            &format!("{PROJECT}/wit/workitems/$Issue?api-version=7.1"),
            json(200, &work_item(7, "Crash on launch", "To Do", "Issue")),
        ),
        (
            Method::Post,
            &format!("{PROJECT}/wit/workItems/7/comments?api-version=7.0-preview.3"),
            json(
                200,
                r#"{"workItemId":7,"commentId":60,"version":1,"text":"a &lt;b&gt;<br>c","createdBy":{"displayName":"Ada Lovelace"},"createdDate":"2026-11-05T10:00:00Z","isDeleted":false}"#,
            ),
        ),
        (
            Method::Get,
            &item,
            json(200, &work_item(7, "Crash on launch", "To Do", "Issue")),
        ),
        (Method::Get, &types, json(200, TYPES)),
        (
            Method::Patch,
            &item,
            json(200, &work_item(7, "Crash on launch", "Done", "Issue")),
        ),
        (
            Method::Patch,
            &item,
            json(200, &work_item(7, "Crash at launch", "Done", "Issue")),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let issue = block_on(azure.create_issue(
        "pat",
        FULL,
        &NewIssue {
            title: "Crash on launch".into(),
            body: "Steps:\n1. Open".into(),
        },
    ))
    .unwrap();
    assert_eq!(issue.number, 7);
    let requests = client.requests();
    assert_eq!(
        requests[1].header_value("Content-Type"),
        Some("application/json-patch+json")
    );
    let sent: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!([
            { "op": "add", "path": "/fields/System.Title", "value": "Crash on launch" },
            { "op": "add", "path": "/fields/System.Description", "value": "Steps:\n1. Open" },
            { "op": "add", "path": "/multilineFieldsFormat/System.Description", "value": "Markdown" },
        ])
    );

    let comment = block_on(azure.add_comment("pat", FULL, ItemKind::Issue, 7, "a <b>\nc")).unwrap();
    assert_eq!(comment.id, "60");
    assert_eq!(comment.body, "a <b>\nc");
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    assert_eq!(sent["text"], "a &lt;b&gt;<br>c");

    block_on(azure.set_open("pat", FULL, ItemKind::Issue, 7, false)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[5].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!([{ "op": "add", "path": "/fields/System.State", "value": "Done" }])
    );

    let rename = ItemEdit {
        title: Some("Crash at launch".into()),
        ..ItemEdit::default()
    };
    block_on(azure.edit_item("pat", FULL, ItemKind::Issue, 7, &rename)).unwrap();
    let body = ItemEdit {
        body: Some("new".into()),
        ..ItemEdit::default()
    };
    assert!(matches!(
        block_on(azure.edit_item("pat", FULL, ItemKind::Issue, 7, &body)),
        Err(Error::Rejected(_))
    ));
    assert!(client.finished());
}

#[test]
fn opens_a_bug_with_repro_steps_where_there_is_no_issue_type() {
    let types = r#"{"value":[{"name":"Task","isDisabled":false,"states":[]},{"name":"Bug","isDisabled":false,"states":[]}]}"#;
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitemtypes?api-version=7.1"),
            json(200, types),
        ),
        (
            Method::Post,
            &format!("{PROJECT}/wit/workitems/$Bug?api-version=7.1"),
            json(200, &work_item(8, "Crash", "New", "Bug")),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    block_on(azure.create_issue(
        "pat",
        FULL,
        &NewIssue {
            title: "Crash".into(),
            body: "It crashes".into(),
        },
    ))
    .unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert_eq!(sent[1]["path"], "/fields/Microsoft.VSTS.TCM.ReproSteps");
    assert_eq!(
        sent[2]["path"],
        "/multilineFieldsFormat/Microsoft.VSTS.TCM.ReproSteps"
    );
    assert!(client.finished());
}

/// Azure DevOps Server 2020's answer to a REST version newer than its own.
const TOO_NEW: &str = r#"{"$id":"1","innerException":null,"message":"The requested REST API version of 7.1 is out of range for this server. The latest REST API version this server supports is 6.0.","typeName":"Microsoft.VisualStudio.Services.WebApi.VssVersionOutOfRangeException, Microsoft.VisualStudio.Services.WebApi","typeKey":"VssVersionOutOfRangeException","errorCode":0,"eventId":3000}"#;

const SERVER_ME: &str = r#"{"authenticatedUser":{"id":"0d1a3b5c-7e9f-4a2b-8c4d-6e8f0a2b4c6d","descriptor":"System.Security.Principal.WindowsIdentity;S-1-5-21-1","providerDisplayName":"Ada Lovelace","isActive":true,"properties":{"Account":{"$type":"System.String","$value":"FABRIKAM\\ada"}}},"instanceId":"c2a9e1f4-0b4e-4f0a-9d0c-5c1d4b3e2a10","deploymentType":"onPremises"}"#;

#[test]
fn signs_in_to_a_server_collection_and_falls_back_to_its_rest_version() {
    let base = "https://tfs.fabrikam.example/tfs/DefaultCollection";
    let repo = format!("{base}/Fiber/_apis/git/repositories/app");
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://tfs.fabrikam.example/tfs/DefaultCollection/_apis/connectionData",
            json(200, SERVER_ME),
        ),
        // 7.1 is refused once; the version the server names is kept.
        (
            Method::Get,
            "https://tfs.fabrikam.example/tfs/DefaultCollection/_apis/git/repositories?api-version=7.1",
            json(400, TOO_NEW),
        ),
        (
            Method::Get,
            "https://tfs.fabrikam.example/tfs/DefaultCollection/_apis/git/repositories?api-version=6.0",
            json(
                200,
                r#"{"count":1,"value":[{"id":"5febef5a","name":"app","project":{"id":"6ce954b1","name":"Fiber","state":"wellFormed"},"defaultBranch":"refs/heads/main","remoteUrl":"https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app","sshUrl":"ssh://tfs.fabrikam.example:22/tfs/DefaultCollection/Fiber/_git/app"}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!(
                "{repo}/pullrequests?searchCriteria.status=active&$top=50&$skip=0&api-version=6.0"
            ),
            json(
                200,
                &format!(
                    r#"{{"count":1,"value":[{}]}}"#,
                    pull(7, "Fiber speeds", "active", false)
                ),
            ),
        ),
        // A preview API drops to the server's version, still a preview.
        (
            Method::Get,
            &format!(
                "{base}/Fiber/_apis/wit/workItems/3/comments?$top=100&order=asc&api-version=6.0-preview"
            ),
            json(200, r#"{"totalCount":0,"count":0,"comments":[]}"#),
        ),
        // The next provider for the server starts from what it said.
        (
            Method::Get,
            &format!("{repo}?api-version=6.0"),
            json(404, ""),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "tfs.fabrikam.example/tfs/DefaultCollection");
    let account = block_on(azure.current_user("pat")).unwrap();
    assert_eq!(account.host, "tfs.fabrikam.example");
    assert_eq!(account.api_url, base);
    assert_eq!(account.username, "FABRIKAM\\ada");
    assert_eq!(azure.git_username(&account), "DefaultCollection");
    assert_eq!(
        client.requests()[0].header_value("Authorization"),
        Some("Basic OnBhdA==")
    );

    let page = block_on(azure.repositories(
        "pat",
        &RepositoryQuery {
            search: String::new(),
            cursor: None,
        },
    ))
    .unwrap();
    let found = &page.items[0];
    assert_eq!(found.full_name, "DefaultCollection/Fiber/app");
    assert_eq!(
        found.web_url,
        "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app"
    );

    let pulls = block_on(azure.pull_requests(
        "pat",
        "DefaultCollection/Fiber/app",
        &ItemQuery {
            state: StateFilter::Open,
            cursor: None,
            search: None,
        },
    ))
    .unwrap();
    assert_eq!(pulls.items[0].number, 7);
    assert_eq!(
        pulls.items[0].web_url,
        "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app/pullrequest/7"
    );

    let comments =
        block_on(azure.comments("pat", "DefaultCollection/Fiber/app", ItemKind::Issue, 3)).unwrap();
    assert_eq!(comments.len(), 0);

    let again = AzureDevOps::new(&client, "tfs.fabrikam.example/tfs/DefaultCollection");
    assert!(matches!(
        block_on(again.repository("pat", "DefaultCollection/Fiber/app")),
        Err(Error::NotFound)
    ));
    assert!(client.finished());
}

#[test]
fn steps_down_when_the_server_names_no_version() {
    let base = "https://devops.example.com:8443/Projects";
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://devops.example.com:8443/Projects/_apis/git/repositories?api-version=7.1",
            json(
                400,
                r#"{"message":"The request matched route git/repositories, but the requested REST API version 7.1 was outside the valid version range for this route.","typeKey":"VssVersionOutOfRangeException"}"#,
            ),
        ),
        (
            Method::Get,
            "https://devops.example.com:8443/Projects/_apis/git/repositories?api-version=7.0",
            json(200, r#"{"count":0,"value":[]}"#),
        ),
        // Unauthorized names the server.
        (
            Method::Get,
            "https://devops.example.com:8443/Projects/_apis/connectionData",
            json(401, ""),
        ),
    ]);
    let azure = AzureDevOps::new(&client, &format!("{base}/"));
    let page = block_on(azure.repositories(
        "pat",
        &RepositoryQuery {
            search: String::new(),
            cursor: None,
        },
    ))
    .unwrap();
    assert_eq!(page.items.len(), 0);
    assert!(matches!(
        block_on(azure.current_user("pat")),
        Err(Error::Unauthorized(host)) if host == "devops.example.com:8443"
    ));
    assert!(client.finished());
}

const TEAMS: &str = "https://dev.azure.com/fabrikam/_apis/projects/Fiber%20Cloud/teams";

#[test]
fn asks_team_members_to_review_without_resetting_votes() {
    let members = r#"{"value":[{"isTeamAdmin":false,"identity":{"id":"3b5f0c34","displayName":"Christie Church","uniqueName":"church@fabrikam.com","imageUrl":"https://dev.azure.com/fabrikam/_api/_common/identityImage?id=3b5f0c34"}},{"isTeamAdmin":true,"identity":{"id":"19d9411e","displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"}},{"identity":{"id":"7f1c","displayName":"[Fiber Cloud]\\Reviewers","isContainer":true}}],"count":3}"#;
    let others = r#"{"value":[{"identity":{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"}},{"identity":{"id":"19d9411e","displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"}}],"count":2}"#;
    let teams = r#"{"value":[{"id":"564e8204","name":"Fiber Cloud Team"},{"id":"9a1b","name":"Quality assurance"}],"count":2}"#;
    let list_teams = || {
        [
            (
                Method::Get,
                format!("{TEAMS}?$top=100&api-version=7.1"),
                json(200, teams),
            ),
            (
                Method::Get,
                format!("{TEAMS}/564e8204/members?$top=100&api-version=7.1"),
                json(200, members),
            ),
            (
                Method::Get,
                format!("{TEAMS}/9a1b/members?$top=100&api-version=7.1"),
                json(200, others),
            ),
        ]
    };
    let mut script: Vec<(Method, String, _)> = list_teams().into();
    script.push((
        Method::Get,
        api("/pullRequests/22?api-version=7.1"),
        json(200, &pull(22, "A new feature", "active", false)),
    ));
    script.extend(list_teams());
    script.push((
        Method::Put,
        api("/pullRequests/22/reviewers/3b5f0c34?api-version=7.1"),
        json(200, r#"{"vote":0,"id":"3b5f0c34","isRequired":false}"#),
    ));
    let script: Vec<(Method, &str, _)> = script
        .iter()
        .map(|(m, u, r)| (*m, u.as_str(), r.clone()))
        .collect();
    let client = Recorded::new(script);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_request_reviewers());
    let people = block_on(azure.reviewer_candidates("pat", FULL)).unwrap();
    let names: Vec<_> = people.iter().map(|p| p.username.as_str()).collect();
    // People only, once each, by name.
    assert_eq!(
        names,
        [
            "church@fabrikam.com",
            "mcleod@fabrikam.com",
            "paulk@fabrikam.com"
        ]
    );
    assert_eq!(people[0].display_name.as_deref(), Some("Christie Church"));

    // Normal Paulk already voted: asking again would reset the vote.
    block_on(azure.request_reviewers(
        "pat",
        FULL,
        22,
        &["Church@fabrikam.com".into(), "paulk@fabrikam.com".into()],
    ))
    .unwrap();
    let requests = client.requests();
    let sent: serde_json::Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert_eq!(sent["id"], "3b5f0c34");
    assert_eq!(sent["vote"], 0);
    assert_eq!(sent["isRequired"], false);
    assert!(client.finished());
}

#[test]
fn drafts_and_auto_completes_pull_requests() {
    let with_options = pull(22, "A new feature", "active", false).replacen(
        r#""mergeStatus""#,
        r#""completionOptions":{"deleteSourceBranch":true,"mergeCommitMessage":"Ship it","bypassPolicy":true,"bypassReason":"Hotfix"},"mergeStatus""#,
        1,
    );
    let client = Recorded::new(vec![
        (
            Method::Patch,
            &api("/pullRequests/22?api-version=7.1"),
            json(200, &pull(22, "A new feature", "active", true)),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/connectionData",
            json(200, ME),
        ),
        (
            Method::Get,
            &api("/pullRequests/22?api-version=7.1"),
            json(200, &with_options),
        ),
        (
            Method::Patch,
            &api("/pullRequests/22?api-version=7.1"),
            json(200, &with_options),
        ),
        (
            Method::Patch,
            &api("/pullRequests/22?api-version=7.1"),
            json(200, &with_options),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_set_draft() && azure.can_auto_merge());
    assert_eq!(
        block_on(azure.set_draft("pat", FULL, 22, true)).unwrap(),
        None
    );
    let body = |i: usize| -> serde_json::Value {
        serde_json::from_slice(&client.requests()[i].body).unwrap()
    };
    assert_eq!(body(0), serde_json::json!({ "isDraft": true }));

    block_on(azure.set_auto_merge(
        "pat",
        FULL,
        22,
        Some(&MergeOptions {
            delete_branch: Some(false),
            ..MergeOptions::new(MergeMethod::Squash)
        }),
    ))
    .unwrap();
    let sent = body(3);
    assert_eq!(
        sent["autoCompleteSetBy"]["id"],
        "d6245f20-2af8-44f4-9451-8107cb2767db"
    );
    // The strategy picked, deleting the branch as chosen (Bonsai's box
    // starts from the pull request's own setting), and the other options
    // set on Azure DevOps kept.
    assert_eq!(sent["completionOptions"]["mergeStrategy"], "squash");
    assert_eq!(sent["completionOptions"]["deleteSourceBranch"], false);
    assert_eq!(sent["completionOptions"]["mergeCommitMessage"], "Ship it");
    // Never over the policies auto-complete waits for.
    assert!(sent["completionOptions"].get("bypassPolicy").is_none());
    assert!(sent["completionOptions"].get("bypassReason").is_none());

    block_on(azure.set_auto_merge("pat", FULL, 22, None)).unwrap();
    assert_eq!(
        body(4),
        serde_json::json!({ "autoCompleteSetBy": { "id": "00000000-0000-0000-0000-000000000000" } })
    );
    assert!(client.finished());
}

#[test]
fn lists_involved_pull_requests_across_projects() {
    let projects = r#"{"count":2,"value":[{"id":"a7573007","name":"Fiber Cloud","state":"wellFormed"},{"id":"eb6e4656","name":"Boards Only","state":"wellFormed"}]}"#;
    let search = |project: &str, who: &str| {
        format!(
            "https://dev.azure.com/fabrikam/{project}/_apis/git/pullrequests?searchCriteria.status=active&searchCriteria.{who}=d6245f20-2af8-44f4-9451-8107cb2767db&$top=50&api-version=7.1"
        )
    };
    // Ada is asked on 22 and hasn't voted; on 23 she approved already.
    let asked = |id: u64, vote: i32| {
        pull(id, "A new feature", "active", false).replacen(
            r#""reviewers":["#,
            &format!(
                r#""reviewers":[{{"vote":{vote},"id":"d6245f20-2af8-44f4-9451-8107cb2767db","displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"}},"#
            ),
            1,
        )
    };
    let review_list = format!(
        r#"{{"count":2,"value":[{},{}]}}"#,
        asked(22, 0),
        asked(23, 10)
    );
    let mine = format!(
        r#"{{"count":1,"value":[{}]}}"#,
        pull(24, "Tabs", "active", true)
    );
    let fiber_reviews = search("Fiber%20Cloud", "reviewerId");
    let boards_reviews = search("Boards%20Only", "reviewerId");
    let fiber_mine = search("Fiber%20Cloud", "creatorId");
    let boards_mine = search("Boards%20Only", "creatorId");
    let me = "https://dev.azure.com/fabrikam/_apis/connectionData";
    let list = "https://dev.azure.com/fabrikam/_apis/projects?$top=100&api-version=7.1";
    let client = Recorded::new(vec![
        (Method::Get, me, json(200, ME)),
        (Method::Get, list, json(200, projects)),
        (Method::Get, &fiber_reviews, json(200, &review_list)),
        (
            Method::Get,
            &boards_reviews,
            json(
                404,
                r#"{"message":"TF200016: The following project does not have Repos enabled."}"#,
            ),
        ),
        (Method::Get, me, json(200, ME)),
        (Method::Get, list, json(200, projects)),
        (Method::Get, &fiber_mine, json(200, &mine)),
        (
            Method::Get,
            &boards_mine,
            json(200, r#"{"count":0,"value":[]}"#),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert!(azure.can_list_involved() && azure.can_list_review_requests());
    assert!(!AzureDevOps::new(&client, "dev.azure.com").can_list_involved());

    let review =
        block_on(azure.involved_pull_requests("pat", Involvement::ReviewRequested)).unwrap();
    let found: Vec<_> = review
        .iter()
        .map(|p| (p.repository.as_str(), p.pull.number))
        .collect();
    assert_eq!(found, [("fabrikam/Fiber Cloud/app", 22)]);
    assert_eq!(
        review[0].pull.web_url,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app/pullrequest/22"
    );

    let authored = block_on(azure.involved_pull_requests("pat", Involvement::Authored)).unwrap();
    assert_eq!(authored.len(), 1);
    assert_eq!(authored[0].pull.number, 24);
    assert_eq!(authored[0].pull.state, ItemState::Draft);
    assert!(client.finished());
}

#[test]
fn queues_pipelines_and_edits_own_comments() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            &api("?api-version=7.1"),
            json(
                200,
                r#"{"id":"3411ebc1","name":"app","project":{"id":"a7573007","name":"Fiber Cloud"}}"#,
            ),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/definitions?repositoryId=3411ebc1&repositoryType=TfsGit&queryOrder=definitionNameAscending&includeAllProperties=true&$top=100&api-version=7.1",
            json(
                200,
                r#"{"count":3,"value":[{"id":5,"name":"CI","path":"\\","queueStatus":"enabled","process":{"yamlFilename":"/azure-pipelines.yml","type":2}},{"id":6,"name":"Nightly","path":"\\Builds","queueStatus":"enabled","process":{"phases":[],"type":1}},{"id":7,"name":"Old","queueStatus":"disabled","process":{"yamlFilename":"old.yml","type":2}}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds?api-version=7.1",
            json(200, r#"{"id":1234,"status":"notStarted"}"#),
        ),
        (
            Method::Patch,
            &api("/pullRequests/22/threads/149/comments/2?api-version=7.1"),
            json(200, r#"{"id":2,"content":"Better words"}"#),
        ),
        (
            Method::Delete,
            &api("/pullRequests/22/threads/149/comments/2?api-version=7.1"),
            json(200, ""),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/wit/workItems/12/comments/50?api-version=7.1-preview.4",
            json(200, r#"{"id":50,"text":"a","format":"html"}"#),
        ),
        (
            Method::Patch,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/wit/workItems/12/comments/50?format=html&api-version=7.1-preview.4",
            json(200, r#"{"id":50,"text":"a &lt; b"}"#),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/wit/workItems/12/comments/51?api-version=7.1-preview.4",
            json(200, r#"{"id":51,"text":"**a**","format":"markdown"}"#),
        ),
        (
            Method::Patch,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/wit/workItems/12/comments/51?format=markdown&api-version=7.1-preview.4",
            json(
                200,
                r#"{"id":51,"text":"a < **b**\nc","format":"markdown"}"#,
            ),
        ),
        (
            Method::Delete,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/wit/workItems/12/comments/50?api-version=7.1-preview.4",
            json(200, r#"{"id":50,"isDeleted":true}"#),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_start_runs() && azure.can_edit_comments() && azure.can_edit_line_comments());
    let pipelines = block_on(azure.workflows("pat", FULL)).unwrap();
    let found: Vec<_> = pipelines
        .iter()
        .map(|w| (w.id.as_str(), w.name.as_str(), w.path.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("5", "CI", "azure-pipelines.yml"),
            ("6", "Nightly", "Classic pipeline")
        ]
    );
    block_on(azure.start_run("pat", FULL, "5", "feature/x", &RunInputs::default())).unwrap();
    let body = |i: usize| -> serde_json::Value {
        serde_json::from_slice(&client.requests()[i].body).unwrap()
    };
    assert_eq!(
        body(2),
        serde_json::json!({ "definition": { "id": 5 }, "sourceBranch": "refs/heads/feature/x" })
    );

    block_on(azure.edit_line_comment("pat", FULL, 22, "149/2", "Better words")).unwrap();
    assert_eq!(body(3), serde_json::json!({ "content": "Better words" }));
    block_on(azure.delete_comment("pat", FULL, ItemKind::PullRequest, 22, "149/2")).unwrap();
    block_on(azure.edit_comment("pat", FULL, ItemKind::Issue, 12, "50", "a < b")).unwrap();
    assert_eq!(body(6), serde_json::json!({ "text": "a &lt; b" }));
    // A Markdown comment stays Markdown, as written.
    block_on(azure.edit_comment("pat", FULL, ItemKind::Issue, 12, "51", "a < **b**\nc")).unwrap();
    assert_eq!(body(8), serde_json::json!({ "text": "a < **b**\nc" }));
    block_on(azure.delete_comment("pat", FULL, ItemKind::Issue, 12, "50")).unwrap();
    // Not an id Bonsai gave out.
    assert!(matches!(
        block_on(azure.edit_comment("pat", FULL, ItemKind::PullRequest, 22, "149", "x")),
        Err(Error::NotFound)
    ));
    assert!(client.finished());
}

#[test]
fn completes_with_a_message_keeping_the_pull_requests_own_options() {
    let with_options = pull(23, "Tabs", "active", false).replace(
        r#""mergeStatus":"succeeded""#,
        r#""mergeStatus":"succeeded","completionOptions":{"transitionWorkItems":true,"mergeCommitMessage":"Old"}"#,
    );
    let client = Recorded::new(vec![
        (
            Method::Get,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &with_options),
        ),
        (
            Method::Patch,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &pull(23, "Tabs", "completed", false)),
        ),
        (
            Method::Get,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &with_options),
        ),
        (
            Method::Patch,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &pull(23, "Tabs", "active", false)),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let head = "ae875f124fe5c625664fae12af26cc294ed1575f";
    let options = MergeOptions {
        method: MergeMethod::Squash,
        title: Some("Merged PR 23: Tabs".into()),
        message: Some("Adds tabs".into()),
        delete_branch: Some(true),
        expected_head: Some(head.into()),
    };
    block_on(azure.merge_pull_request("pat", FULL, 23, &options)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    assert_eq!(sent["lastMergeSourceCommit"]["commitId"], head);
    let completion = &sent["completionOptions"];
    assert_eq!(completion["mergeStrategy"], "squash");
    assert_eq!(
        completion["mergeCommitMessage"],
        "Merged PR 23: Tabs\n\nAdds tabs"
    );
    assert_eq!(completion["deleteSourceBranch"], true);
    assert_eq!(completion["transitionWorkItems"], true);

    // Auto-complete takes the same options.
    let auto = MergeOptions {
        expected_head: None,
        ..options.clone()
    };
    let client_me = Recorded::new(vec![
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/connectionData",
            json(200, ME),
        ),
        (
            Method::Get,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &with_options),
        ),
        (
            Method::Patch,
            &api("/pullRequests/23?api-version=7.1"),
            json(200, &pull(23, "Tabs", "active", false)),
        ),
    ]);
    let azure_me = AzureDevOps::new(&client_me, "dev.azure.com");
    block_on(azure_me.set_auto_merge("pat", FULL, 23, Some(&auto))).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client_me.requests()[2].body).unwrap();
    assert_eq!(sent["completionOptions"]["deleteSourceBranch"], true);
    assert_eq!(
        sent["completionOptions"]["mergeCommitMessage"],
        "Merged PR 23: Tabs\n\nAdds tabs"
    );
    assert_eq!(sent["completionOptions"]["transitionWorkItems"], true);
    assert!(client_me.finished());

    // A head that moved since is refused before anything is sent.
    let moved = MergeOptions {
        expected_head: Some("0000000".into()),
        ..options
    };
    assert_eq!(
        block_on(azure.merge_pull_request("pat", FULL, 23, &moved)),
        Err(Error::HeadMoved)
    );
    // Retargeting names the new branch in full.
    let base = ItemEdit {
        base: Some("release".into()),
        ..ItemEdit::default()
    };
    block_on(azure.edit_item("pat", FULL, ItemKind::PullRequest, 23, &base)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[3].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({ "targetRefName": "refs/heads/release" })
    );
    assert!(client.finished());
}

#[test]
fn reads_one_pull_request_as_it_stands_now() {
    // Read again by itself, as after a merge elsewhere: before, Azure
    // DevOps answered "not found" without asking.
    let client = Recorded::new(vec![(
        Method::Get,
        &api("/pullRequests/22?api-version=7.1"),
        json(200, &pull(22, "Faster sync", "completed", false)),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let pull = block_on(azure.pull_request("t", FULL, 22)).unwrap();
    assert_eq!(pull.number, 22);
    assert_eq!(pull.title, "Faster sync");
    assert_eq!(pull.state, ItemState::Merged);
    assert_eq!(pull.head, "npaulk/my_work");
    assert!(client.finished());
}

/// Answers a blob's request the way the app's client does one longer
/// than was asked for, and everything else from a script.
struct TooLarge<'a>(&'a Recorded);

impl bonsai_providers::HttpClient for TooLarge<'_> {
    fn send(
        &self,
        request: bonsai_providers::Request,
    ) -> bonsai_providers::BoxFuture<'_, Result<bonsai_providers::Response, String>> {
        if request.url.contains("/blobs/b1g00001") {
            assert_eq!(request.max_response, Some(1024 * 1024));
            return Box::pin(async { Err(bonsai_providers::TOO_LARGE.to_owned()) });
        }
        bonsai_providers::HttpClient::send(&self.0, request)
    }
}

/// A file too large to show lists without its lines, and the others
/// keep theirs: its blob is given up on as it is read, not held.
#[test]
fn lists_a_file_too_large_to_show_without_lines() {
    let mut script = iterations_and_changes(
        r#"{"changeEntries":[{"changeTrackingId":1,"changeId":1,"item":{"objectId":"b1g00001","path":"/data.csv"},"changeType":"add"},{"changeTrackingId":2,"changeId":2,"item":{"objectId":"b1g00003","originalObjectId":"b1g00002","path":"/src/a.rs"},"changeType":"edit"}]}"#,
    );
    script.extend([
        (Method::Get, blob_url("b1g00002"), blob("a\n")),
        (Method::Get, blob_url("b1g00003"), blob("b\n")),
    ]);
    let script = recorded(&script);
    let files = block_on(
        AzureDevOps::new(TooLarge(&script), "dev.azure.com").changed_files("pat", FULL, 22),
    )
    .unwrap();
    assert_eq!(files[0].patch, None);
    assert_eq!(files[1].patch.as_deref(), Some("@@ -1,1 +1,1 @@\n-a\n+b"));
    assert!(script.finished());
}

/// A host that answers each request by the first route its URL contains,
/// in any order and as often as asked, and keeps what it was asked.
struct Routes {
    routes: Vec<(String, Result<bonsai_providers::Response, String>)>,
    seen: std::sync::Mutex<Vec<bonsai_providers::Request>>,
}

impl Routes {
    fn new(routes: Vec<(String, Result<bonsai_providers::Response, String>)>) -> Self {
        Self {
            routes,
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// The iterations of pull request 22, its latest's `changes`, and
    /// `blobs` by id.
    fn of_files(
        changes: &str,
        blobs: Vec<(&str, Result<bonsai_providers::Response, String>)>,
    ) -> Self {
        let mut routes: Vec<_> = iterations_and_changes(changes)
            .into_iter()
            .rev()
            .map(|(_, url, response)| (url, Ok(response)))
            .collect();
        routes.extend(
            blobs
                .into_iter()
                .map(|(id, answer)| (format!("/blobs/{id}?"), answer)),
        );
        Self::new(routes)
    }

    /// How many times a URL containing `part` was asked for.
    fn asked(&self, part: &str) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|r| r.url.contains(part)).count()
    }
}

impl bonsai_providers::HttpClient for &Routes {
    fn send(
        &self,
        request: bonsai_providers::Request,
    ) -> bonsai_providers::BoxFuture<'_, Result<bonsai_providers::Response, String>> {
        let answer = self
            .routes
            .iter()
            .find(|(part, _)| request.url.contains(part.as_str()))
            .map_or_else(
                || panic!("nothing answers {}", request.url),
                |(_, answer)| answer.clone(),
            );
        self.seen.lock().unwrap().push(request);
        Box::pin(async move { answer })
    }
}

/// One edited file, `/src/a.rs`, between blobs `old` and `new`.
fn one_edit(old: &str, new: &str) -> String {
    format!(
        r#"{{"changeEntries":[{{"changeTrackingId":1,"changeId":1,"item":{{"objectId":"{new}","originalObjectId":"{old}","path":"/src/a.rs"}},"changeType":"edit"}}]}}"#
    )
}

/// A blob that couldn't be read fails the files, and ends the reading:
/// before, every other file's blobs were still asked for, to be thrown
/// away.
#[test]
fn a_blob_that_wasnt_answered_stops_the_other_reads() {
    let entries: Vec<String> = (0..20)
        .map(|n| {
            format!(
                r#"{{"changeTrackingId":{n},"changeId":{n},"item":{{"objectId":"st0p{n:02}0b","originalObjectId":"st0p{n:02}0a","path":"/src/f{n}.rs"}},"changeType":"edit"}}"#
            )
        })
        .collect();
    let changes = format!(r#"{{"changeEntries":[{}]}}"#, entries.join(","));
    let host = Routes::of_files(
        &changes,
        vec![
            ("st0p000a", Err("connection refused".to_owned())),
            ("st0p", Ok(blob("a\n"))),
        ],
    );
    let files = block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22));
    assert!(matches!(files, Err(Error::Network { .. })), "{files:?}");
    // Six files are read at once: no more than their two blobs each.
    let asked = host.asked("/blobs/");
    assert!(asked <= 12, "{asked} blobs were asked for");
}

/// A blob too large to show always will be, its id being its content's
/// hash: it is asked for once. Before, on every refresh.
#[test]
fn asks_for_a_blob_too_large_to_show_once() {
    let host = Routes::of_files(
        &one_edit("b1g10001", "b1g10002"),
        vec![
            ("b1g10001", Ok(blob("a\n"))),
            ("b1g10002", Err(bonsai_providers::TOO_LARGE.to_owned())),
        ],
    );
    for _ in 0..2 {
        let files =
            block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22))
                .unwrap();
        assert_eq!(files[0].patch, None);
    }
    assert_eq!(host.asked("/blobs/b1g10002"), 1);
    assert_eq!(host.asked("/blobs/"), 2);

    // One the client read whole though it is longer than was asked for.
    let long = "a\n".repeat(600 * 1024);
    let host = Routes::of_files(
        &one_edit("b1g20001", "b1g20002"),
        vec![("b1g20001", Ok(blob("a\n"))), ("b1g20002", Ok(blob(&long)))],
    );
    for _ in 0..2 {
        let files =
            block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22))
                .unwrap();
        assert_eq!(files[0].patch, None);
    }
    assert_eq!(host.asked("/blobs/"), 2);
}

/// A blob the server won't give this account (403), or says it hasn't
/// got (404), may be given another time: it is asked for again.
#[test]
fn asks_again_for_a_blob_the_server_would_not_give() {
    for (status, old, new) in [(403, "den10001", "den10002"), (404, "den20001", "den20002")] {
        let refused = json(status, r#"{"message":"TF401019: no."}"#);
        let host = Routes::of_files(
            &one_edit(old, new),
            vec![(old, Ok(blob("a\n"))), (new, Ok(refused))],
        );
        for _ in 0..2 {
            let files =
                block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22))
                    .unwrap();
            assert_eq!(files[0].patch, None, "{status}");
        }
        assert_eq!(host.asked(&format!("/blobs/{new}")), 2, "{status}");
    }
}

/// Only the client's own word for it is an answer too long. Before, any
/// error that said "too large" or "file size" was taken for one, and a
/// request that never got an answer listed the file as having no lines.
#[test]
fn only_the_clients_own_word_is_a_blob_too_large() {
    for words in [
        "The requested URL returned error: 431 Request Header Fields Too Large",
        "Failed writing received data to disk: file size limit",
        "the response is too large.",
    ] {
        let host = Routes::of_files(
            &one_edit("w0rd0001", "w0rd0002"),
            vec![
                ("w0rd0001", Ok(blob("a\n"))),
                ("w0rd0002", Err(words.to_owned())),
            ],
        );
        let files =
            block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22));
        assert!(
            matches!(files, Err(Error::Network { .. })),
            "{words}: {files:?}"
        );
    }
    assert!(
        Error::Network {
            host: "dev.azure.com".into(),
            message: bonsai_providers::TOO_LARGE.into()
        }
        .is_too_large()
    );
}

/// A blob answered with a sign-in page (203) or 401 is a token that is
/// no longer taken, and one answered 429 a host that said to wait: the
/// read fails saying so, and the file isn't taken to have no lines.
#[test]
fn a_blob_refused_for_the_token_or_the_rate_fails_the_files() {
    let sign_in = bonsai_providers::Response {
        status: 203,
        headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
        body: b"<html>Sign in</html>".to_vec(),
    };
    let wait = recorded::with_header(json(429, "{}"), "Retry-After", "30");
    for (answer, old, new) in [
        (sign_in, "s1gn0001", "s1gn0002"),
        (json(401, "{}"), "s1gn0003", "s1gn0004"),
        (wait, "s1gn0005", "s1gn0006"),
    ] {
        let status = answer.status;
        let host = Routes::of_files(
            &one_edit(old, new),
            vec![(old, Ok(blob("a\n"))), (new, Ok(answer))],
        );
        let files =
            block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22));
        let expected = if status == 429 {
            matches!(&files, Err(Error::RateLimited(host, _)) if host == "dev.azure.com")
        } else {
            files == Err(Error::Unauthorized("dev.azure.com".to_owned()))
        };
        assert!(expected, "{status}: {files:?}");
        // Nothing was remembered of it: the lines show once it answers.
        let host = Routes::of_files(
            &one_edit(old, new),
            vec![(old, Ok(blob("a\n"))), (new, Ok(blob("b\n")))],
        );
        let files =
            block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22))
                .unwrap();
        assert_eq!(
            files[0].patch.as_deref(),
            Some("@@ -1,1 +1,1 @@\n-a\n+b"),
            "{status}"
        );
    }
}

/// A file's blobs aren't kept by the client that asks again about what
/// it has: the hunks made of them are remembered instead. Before, they
/// were kept where the images of comments are, up to a megabyte each,
/// and pushed those out.
#[test]
fn a_blob_is_not_kept_where_images_are() {
    let validated = |text: &str, etag: &str| recorded::with_header(blob(text), "ETag", etag);
    let host = Routes::of_files(
        &one_edit("k3pt0001", "k3pt0002"),
        vec![
            ("k3pt0001", Ok(validated(&"a\n".repeat(2000), "\"1\""))),
            ("k3pt0002", Ok(validated(&"b\n".repeat(2000), "\"2\""))),
        ],
    );
    let client = std::sync::Arc::new(bonsai_providers::ConditionalClient::new(&host));
    let files =
        block_on(AzureDevOps::new(client.clone(), "dev.azure.com").changed_files("pat", FULL, 22))
            .unwrap();
    assert_eq!((files[0].additions, files[0].deletions), (2000, 2000));
    assert_eq!(client.kept_image_bytes(), 0);
    assert_eq!(client.kept_bytes(), 0);
    let seen = host.seen.lock().unwrap();
    let blobs: Vec<_> = seen.iter().filter(|r| r.url.contains("/blobs/")).collect();
    assert_eq!(blobs.len(), 2);
    for request in blobs {
        assert_eq!(header(request, "Cache-Control"), Some("no-store"));
        assert_eq!(request.max_response, Some(1024 * 1024));
    }
}

/// The hunks Azure DevOps's files get have no file header, so a line
/// that starts `--` or `++` is counted. Before, an SQL comment taken
/// away (`--- note` in the hunk) wasn't.
#[test]
fn counts_changed_lines_that_start_like_a_file_header() {
    let host = Routes::of_files(
        &one_edit("c0un0001", "c0un0002"),
        vec![
            ("c0un0001", Ok(blob("-- note\nselect 1;\n"))),
            ("c0un0002", Ok(blob("++ more\n++i;\nselect 1;\n"))),
        ],
    );
    let files =
        block_on(AzureDevOps::new(&host, "dev.azure.com").changed_files("pat", FULL, 22)).unwrap();
    assert_eq!(
        files[0].patch.as_deref(),
        Some("@@ -1,2 +1,3 @@\n--- note\n+++ more\n+++i;\n select 1;")
    );
    assert_eq!((files[0].additions, files[0].deletions), (2, 1));
}

/// A thread on `/src/a.rs` as the list has it: `place` is its
/// `threadContext`, and `tracking` its `pullRequestThreadContext`.
fn line_thread(id: u64, place: &str, tracking: &str) -> String {
    format!(
        r#"{{"id":{id},"publishedDate":"2026-11-02T10:0{id}:00Z","comments":[{{"id":1,"parentCommentId":0,"author":{{"displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"}},"content":"Thread {id}","publishedDate":"2026-11-02T10:0{id}:00Z","commentType":"text"}}],"status":"active","threadContext":{place},"pullRequestThreadContext":{tracking},"isDeleted":false}}"#
    )
}

const TRACKED_THREADS: &str =
    "/pullRequests/22/threads?$iteration=2&$baseIteration=0&api-version=7.1";
const PLAIN_THREADS: &str = "/pullRequests/22/threads?api-version=7.1";

/// A thread stays at the lines it was made on, in the diff that showed
/// then. The diff that shows is the latest iteration's, so the threads
/// are asked for as they are there: one made on line 5 before a push
/// that put three lines above it shows on line 8. Before, it showed on
/// line 5, beside other code.
#[test]
fn reads_line_threads_where_they_are_in_the_latest_iteration() {
    let made_at = r#""iterationContext":{"firstComparingIteration":1,"secondComparingIteration":1},"changeTrackingId":1"#;
    let threads = [
        // Followed: its place is the one in iteration 2, and where it
        // was made is beside it.
        line_thread(
            1,
            r#"{"filePath":"/src/a.rs","rightFileStart":{"line":8,"offset":1},"rightFileEnd":{"line":8,"offset":4}}"#,
            &format!(
                r#"{{{made_at},"trackingCriteria":{{"firstComparingIteration":2,"secondComparingIteration":2,"origFilePath":"/src/a.rs","origRightFileStart":{{"line":5,"offset":1}},"origRightFileEnd":{{"line":5,"offset":4}}}}}}"#
            ),
        ),
        // Made on iteration 2: nothing to follow.
        line_thread(
            2,
            r#"{"filePath":"/src/a.rs","leftFileStart":{"line":3,"offset":1},"leftFileEnd":{"line":4,"offset":1}}"#,
            r#"{"iterationContext":{"firstComparingIteration":2,"secondComparingIteration":2},"changeTrackingId":1}"#,
        ),
        // Followed to nowhere: it keeps the place it was made at, to
        // stay on the diff.
        line_thread(
            3,
            "null",
            &format!(
                r#"{{{made_at},"trackingCriteria":{{"firstComparingIteration":2,"secondComparingIteration":2,"origFilePath":"/src/a.rs","origRightFileStart":{{"line":6,"offset":1}},"origRightFileEnd":{{"line":7,"offset":1}}}}}}"#
            ),
        ),
        // The same, with a place that names no line.
        line_thread(
            4,
            r#"{"filePath":"/src/a.rs","rightFileStart":{"line":0,"offset":0},"rightFileEnd":{"line":-1,"offset":0}}"#,
            &format!(
                r#"{{{made_at},"trackingCriteria":{{"firstComparingIteration":2,"secondComparingIteration":2,"origFilePath":"/src/old.rs","origLeftFileStart":{{"line":2,"offset":1}},"origLeftFileEnd":{{"line":2,"offset":1}}}}}}"#
            ),
        ),
    ];
    let client = Recorded::new(vec![
        (
            Method::Get,
            &api("/pullRequests/22/iterations?api-version=7.1"),
            json(200, ITERATIONS),
        ),
        (
            Method::Get,
            &api(TRACKED_THREADS),
            json(
                200,
                &format!(r#"{{"value":[{}],"count":4}}"#, threads.join(",")),
            ),
        ),
    ]);
    let lines = block_on(AzureDevOps::new(&client, "dev.azure.com").line_comments("pat", FULL, 22))
        .unwrap();
    let places: Vec<_> = lines
        .iter()
        .map(|c| {
            (
                c.path.as_str(),
                c.start_line,
                c.line,
                c.old_start_line,
                c.old_line,
            )
        })
        .collect();
    assert_eq!(
        places,
        [
            ("src/a.rs", None, Some(8), None, None),
            ("src/a.rs", None, None, Some(3), Some(4)),
            ("src/a.rs", Some(6), Some(7), None, None),
            ("src/old.rs", None, None, None, Some(2)),
        ]
    );
    assert!(client.finished());
}

/// Where there is no iteration to follow the threads to, or the server
/// won't follow them, they are read as they are; a server that didn't
/// answer fails the read.
#[test]
fn reads_line_threads_as_they_are_where_none_can_be_followed() {
    let iterations = api("/pullRequests/22/iterations?api-version=7.1");
    let threads = format!(
        r#"{{"value":[{}],"count":1}}"#,
        line_thread(
            1,
            r#"{"filePath":"/src/a.rs","rightFileStart":{"line":5,"offset":1},"rightFileEnd":{"line":5,"offset":4}}"#,
            "null"
        )
    );
    let refused = r#"{"message":"TF401180: The requested pull request iteration was not found."}"#;
    let scripts = [
        // A pull request from before Azure DevOps kept iterations.
        vec![
            (
                Method::Get,
                iterations.as_str(),
                json(200, r#"{"value":[],"count":0}"#),
            ),
            (Method::Get, PLAIN_THREADS, json(200, &threads)),
        ],
        vec![
            (Method::Get, iterations.as_str(), json(404, refused)),
            (Method::Get, PLAIN_THREADS, json(200, &threads)),
        ],
        vec![
            (Method::Get, iterations.as_str(), json(200, ITERATIONS)),
            (Method::Get, TRACKED_THREADS, json(400, refused)),
            (Method::Get, PLAIN_THREADS, json(200, &threads)),
        ],
    ];
    for script in scripts {
        let script: Vec<_> = script
            .into_iter()
            .map(|(method, url, response)| {
                let url = if url.starts_with('/') {
                    api(url)
                } else {
                    url.to_owned()
                };
                (method, url, response)
            })
            .collect();
        let client = recorded(&script);
        let lines =
            block_on(AzureDevOps::new(&client, "dev.azure.com").line_comments("pat", FULL, 22))
                .unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].line, Some(5));
        assert!(client.finished());
    }
    for unanswered in [recorded::unreachable(), json(503, "{}")] {
        let client = Recorded::new(vec![(Method::Get, iterations.as_str(), unanswered.clone())]);
        let lines =
            block_on(AzureDevOps::new(&client, "dev.azure.com").line_comments("pat", FULL, 22));
        assert!(lines.is_err(), "{lines:?}");
        let tracked = api(TRACKED_THREADS);
        let client = Recorded::new(vec![
            (Method::Get, iterations.as_str(), json(200, ITERATIONS)),
            (Method::Get, tracked.as_str(), unanswered),
        ]);
        let lines =
            block_on(AzureDevOps::new(&client, "dev.azure.com").line_comments("pat", FULL, 22));
        assert!(lines.is_err(), "{lines:?}");
        assert!(client.finished());
    }
}

/// A new thread says which diff it was made on only when that is known
/// whole: the latest iteration, and the file's change in it. A removed
/// line of a renamed file is found by the name it had.
#[test]
fn a_new_line_thread_names_its_diff_when_the_files_change_is_known() {
    let thread = r#"{"id":151,"publishedDate":"2026-11-02T10:00:00Z","comments":[{"id":1,"parentCommentId":0,"author":{"displayName":"Ada Lovelace","uniqueName":"ada@fabrikam.com"},"content":"Why?","publishedDate":"2026-11-02T10:00:00Z","commentType":"text"}],"status":"active","threadContext":{"filePath":"/src/a.rs","leftFileStart":{"line":3,"offset":1},"leftFileEnd":{"line":3,"offset":1}},"isDeleted":false}"#;
    let renamed = r#"{"changeEntries":[{"changeTrackingId":9,"changeId":1,"item":{"objectId":"5ec0f71f","originalObjectId":"ff93e64a","path":"/src/b.rs"},"changeType":"edit, rename","originalPath":"/src/a.rs"}]}"#;
    let target = LineTarget {
        path: "src/b.rs".into(),
        old_path: Some("src/a.rs".into()),
        old_line: Some(3),
        new_line: None,
        start: None,
    };
    let post = (
        Method::Post,
        api("/pullRequests/22/threads?api-version=7.1"),
        json(200, thread),
    );
    let sent = |script: &[(Method, String, bonsai_providers::Response)],
                target: &LineTarget|
     -> serde_json::Value {
        let client = recorded(script);
        block_on(
            AzureDevOps::new(&client, "dev.azure.com")
                .add_line_comment("pat", FULL, 22, "abc", target, "Why?"),
        )
        .unwrap();
        assert!(client.finished());
        let requests = client.requests();
        serde_json::from_slice(&requests.last().unwrap().body).unwrap()
    };

    let mut script = iterations_and_changes(renamed);
    script.push(post.clone());
    let body = sent(&script, &target);
    assert_eq!(body["threadContext"]["filePath"], "/src/a.rs");
    assert_eq!(
        body["pullRequestThreadContext"],
        serde_json::json!({
            "changeTrackingId": 9,
            "iterationContext": {"firstComparingIteration": 2, "secondComparingIteration": 2},
        })
    );

    // A file the list of changes doesn't have (it holds the first
    // hundred), or has without a number to follow it by.
    let other = LineTarget {
        path: "src/z.rs".into(),
        old_path: None,
        old_line: None,
        new_line: Some(1),
        start: None,
    };
    let body = sent(&script, &other);
    assert_eq!(body["threadContext"]["filePath"], "/src/z.rs");
    assert_eq!(body.get("pullRequestThreadContext"), None);
    let mut script = iterations_and_changes(
        r#"{"changeEntries":[{"changeId":1,"item":{"objectId":"5ec0f71f","path":"/src/z.rs"},"changeType":"add"}]}"#,
    );
    script.push(post.clone());
    assert_eq!(sent(&script, &other).get("pullRequestThreadContext"), None);

    // No iterations, or none the server will list: made as before.
    let iterations = api("/pullRequests/22/iterations?api-version=7.1");
    for answer in [
        json(200, r#"{"value":[],"count":0}"#),
        json(404, r#"{"message":"TF401180: not found."}"#),
    ] {
        let script = vec![(Method::Get, iterations.clone(), answer), post.clone()];
        assert_eq!(sent(&script, &other).get("pullRequestThreadContext"), None);
    }
    // The changes not listed: the same.
    let script = vec![
        (Method::Get, iterations.clone(), json(200, ITERATIONS)),
        (
            Method::Get,
            api("/pullRequests/22/iterations/2/changes?$top=100&api-version=7.1"),
            json(404, r#"{"message":"TF401180: not found."}"#),
        ),
        post,
    ];
    assert_eq!(sent(&script, &other).get("pullRequestThreadContext"), None);
}
