//! Searching pull requests and issues on each host, from the list's
//! filter, against recorded API answers.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, GitHub, GitLab, Gitea, ItemKind, ItemQuery, ItemSearch, ItemState,
    Method, Provider, StateFilter, percent_encode,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

fn query(state: StateFilter, filter: &str) -> ItemQuery {
    ItemQuery {
        state,
        cursor: None,
        search: ItemSearch::parse(filter),
    }
}

/// `GET /search/issues`: a closed, merged pull request from 2023, an open
/// draft, and one from another repository that must be left out.
const GITHUB_FOUND: &str = r#"{"total_count":3,"incomplete_results":false,"items":[
 {"url":"https://api.github.com/repos/ada/engine/issues/12","repository_url":"https://api.github.com/repos/ada/engine",
  "html_url":"https://github.com/ada/engine/pull/12","id":1,"node_id":"PR_1","number":12,"title":"Fix crash on start",
  "user":{"login":"grace","avatar_url":"https://avatars.githubusercontent.com/u/2"},"labels":[{"name":"bug","color":"d73a4a"}],
  "state":"closed","state_reason":null,"locked":false,"assignees":[],"milestone":null,"comments":4,
  "created_at":"2023-02-01T09:00:00Z","updated_at":"2023-02-03T09:00:00Z","closed_at":"2023-02-03T09:00:00Z",
  "author_association":"MEMBER","draft":false,
  "pull_request":{"url":"https://api.github.com/repos/ada/engine/pulls/12","html_url":"https://github.com/ada/engine/pull/12",
   "diff_url":"https://github.com/ada/engine/pull/12.diff","patch_url":"https://github.com/ada/engine/pull/12.patch","merged_at":"2023-02-03T09:00:00Z"},
  "body":"The engine crashed on start.","score":1.0},
 {"url":"https://api.github.com/repos/ada/engine/issues/40","repository_url":"https://api.github.com/repos/Ada/Engine",
  "html_url":"https://github.com/ada/engine/pull/40","id":2,"number":40,"title":"Crash reporter",
  "user":{"login":"grace"},"labels":[],"state":"open","comments":0,
  "created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","draft":true,
  "pull_request":{"url":"https://api.github.com/repos/ada/engine/pulls/40","merged_at":null},"body":null,"score":1.0},
 {"url":"https://api.github.com/repos/evil/x/issues/1","repository_url":"https://api.github.com/repos/evil/x",
  "html_url":"https://github.com/evil/x/pull/1","id":3,"number":1,"title":"crash","user":{"login":"mallory"},"labels":[],
  "state":"open","comments":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z",
  "pull_request":{"url":"https://api.github.com/repos/evil/x/pulls/1"},"body":null,"score":1.0}
]}"#;

#[test]
fn github_searches_with_quoted_qualifiers_and_reads_branches_later() {
    let q = r#"repo:ada/engine is:pr in:title,body author:"grace" label:"good first" "crash" "repo:evil/x""#;
    let first = format!(
        "https://api.github.com/search/issues?q={}&sort=updated&order=desc&per_page=50",
        percent_encode(q)
    );
    let next = format!("{first}&page=2");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &first,
            with_header(
                json(200, GITHUB_FOUND),
                "Link",
                &format!(r#"<{next}>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            &next,
            json(
                200,
                r#"{"total_count":3,"incomplete_results":false,"items":[]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/12",
            json(
                200,
                r#"{"number":12,"title":"Fix crash on start","body":"The engine crashed on start.","user":{"login":"grace"},
  "state":"closed","draft":false,"merged_at":"2023-02-03T09:00:00Z","head":{"ref":"fix/crash","sha":"abc12","repo":{"full_name":"ada/engine"}},
  "base":{"ref":"main","repo":{"full_name":"ada/engine"}},"labels":[{"name":"bug","color":"d73a4a"}],
  "created_at":"2023-02-01T09:00:00Z","updated_at":"2023-02-03T09:00:00Z","html_url":"https://github.com/ada/engine/pull/12"}"#,
            ),
        ),
        (
            Method::Get,
            &format!(
                "https://api.github.com/search/issues?q={}&sort=updated&order=desc&per_page=50",
                percent_encode(
                    r#"repo:ada/engine is:issue is:closed in:title,body milestone:"v1.0" "crash""#
                )
            ),
            json(
                200,
                r#"{"total_count":1,"incomplete_results":false,"items":[
 {"url":"https://api.github.com/repos/ada/engine/issues/7","repository_url":"https://api.github.com/repos/ada/engine",
  "html_url":"https://github.com/ada/engine/issues/7","number":7,"title":"Crash","user":{"login":"ada"},"labels":[],
  "state":"closed","state_reason":"not_planned","comments":1,"milestone":{"number":1,"title":"v1.0","due_on":null},
  "created_at":"2022-01-01T09:00:00Z","updated_at":"2022-01-02T09:00:00Z","body":"","score":1.0}]}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.searches_items(ItemKind::PullRequest));
    let search = ItemQuery {
        state: StateFilter::All,
        cursor: None,
        search: Some(ItemSearch {
            text: "crash repo:evil/x".into(),
            author: Some("grace".into()),
            labels: vec!["good first".into()],
            milestone: None,
        }),
    };
    let page = block_on(github.pull_requests("t", "ada/engine", &search)).unwrap();
    // Another repository's result is left out, whatever the query said.
    let got: Vec<_> = page.items.iter().map(|p| (p.number, p.state)).collect();
    assert_eq!(got, [(12, ItemState::Merged), (40, ItemState::Draft)]);
    let old = &page.items[0];
    assert_eq!(old.head, "", "search results have no branches");
    assert_eq!(old.labels[0].name, "bug");
    assert_eq!(old.comments, Some(4));
    assert_eq!(page.next.as_deref(), Some(next.as_str()));

    // Load More pages the search.
    let more = block_on(github.pull_requests(
        "t",
        "ada/engine",
        &ItemQuery {
            cursor: page.next.clone(),
            ..search.clone()
        },
    ))
    .unwrap();
    assert_eq!(more.items.len(), 0);

    // Opening one reads its branches.
    let full = block_on(github.pull_request("t", "ada/engine", 12)).unwrap();
    assert_eq!(
        (full.head.as_str(), full.base.as_str()),
        ("fix/crash", "main")
    );
    assert_eq!(full.state, ItemState::Merged);

    let issues = block_on(github.issues(
        "t",
        "ada/engine",
        &query(StateFilter::Closed, "milestone:v1.0 crash #7"),
    ))
    .unwrap();
    assert_eq!(issues.items.len(), 1);
    assert!(issues.items[0].not_planned);
    assert_eq!(issues.items[0].milestone.as_ref().unwrap().title, "v1.0");
    assert!(client.finished());
}

#[test]
fn gitlab_searches_title_and_description_with_filters() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests?state=all&order_by=updated_at&sort=desc&per_page=50&search=crash%20start&in=title%2Cdescription&author_username=ada&labels=bug%2Cui&milestone=1.0",
            json(
                200,
                r#"[
  {"iid":3,"title":"Fix crash on start","description":"Done","author":{"username":"ada","name":"Ada Lovelace","avatar_url":null},
   "state":"merged","draft":false,"source_branch":"fix","target_branch":"main","source_project_id":1,"target_project_id":1,
   "labels":["bug","ui"],"milestone":{"id":5,"iid":1,"title":"1.0","due_date":null},"user_notes_count":2,
   "created_at":"2023-11-01T09:00:00Z","updated_at":"2023-11-03T09:00:00Z",
   "web_url":"https://gitlab.com/team/engine/-/merge_requests/3"},
  {"iid":4,"title":"Crash on start, again","description":null,"author":{"username":"ada","name":"Ada Lovelace","avatar_url":null},
   "state":"opened","draft":false,"source_branch":"b","target_branch":"main","source_project_id":1,"target_project_id":1,
   "labels":["bug","ui"],"user_notes_count":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z",
   "web_url":"https://gitlab.com/team/engine/-/merge_requests/4"}
]"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/issues?state=opened&order_by=updated_at&sort=desc&per_page=50&search=%22quoted%22%20%26state%3Dall",
            json(200, "[]"),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.searches_items(ItemKind::Issue));
    let page = block_on(gitlab.pull_requests(
        "t",
        "team/engine",
        &query(
            StateFilter::Closed,
            "crash author:ada label:bug label:ui milestone:1.0 start",
        ),
    ))
    .unwrap();
    // Closed keeps what isn't open, as without a search.
    let got: Vec<_> = page.items.iter().map(|p| (p.number, p.state)).collect();
    assert_eq!(got, [(3, ItemState::Merged)]);
    assert_eq!(page.items[0].head, "fix");
    // Words that look like parameters stay inside the search's value.
    let issues = block_on(gitlab.issues(
        "t",
        "team/engine",
        &query(StateFilter::Open, r#""quoted" &state=all"#),
    ))
    .unwrap();
    assert_eq!(issues.items.len(), 0);
    assert!(client.finished());
}

#[test]
fn gitea_searches_through_the_issue_list() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/issues?state=closed&type=pulls&limit=50&q=crash&labels=bug%2Cui&milestones=v1.0&created_by=grace",
            json(
                200,
                r#"[
 {"id":91,"number":12,"title":"Fix crash on start","body":"It crashed.","user":{"id":2,"login":"grace","full_name":"Grace Hopper","avatar_url":null},
  "state":"closed","labels":[{"id":3,"name":"bug","color":"ee0701"},{"id":4,"name":"UI","color":"0000ee"}],"assignees":null,
  "milestone":{"id":1,"title":"v1.0","due_on":null},"comments":3,"created_at":"2023-01-01T09:00:00Z","updated_at":"2023-01-03T09:00:00Z",
  "html_url":"https://codeberg.org/ada/engine/pulls/12","pull_request":{"merged":true,"merged_at":"2023-01-03T09:00:00Z","draft":false,"html_url":"https://codeberg.org/ada/engine/pulls/12"}},
 {"id":92,"number":13,"title":"Crash, only bug","body":"","user":{"id":2,"login":"grace"},
  "state":"closed","labels":[{"id":3,"name":"bug","color":"ee0701"}],"comments":0,"created_at":"2023-01-01T09:00:00Z",
  "updated_at":"2023-01-02T09:00:00Z","html_url":"https://codeberg.org/ada/engine/pulls/13","pull_request":{"merged":false,"merged_at":null}}
]"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/12",
            json(
                200,
                r#"{"number":12,"title":"Fix crash on start","body":"It crashed.","user":{"id":2,"login":"grace"},"state":"closed","merged":true,
  "head":{"ref":"fix/crash","sha":"abc12","repo":{"full_name":"grace/engine"}},"base":{"ref":"main","repo":{"full_name":"ada/engine"}},
  "labels":[],"comments":3,"created_at":"2023-01-01T09:00:00Z","updated_at":"2023-01-03T09:00:00Z","html_url":"https://codeberg.org/ada/engine/pulls/12"}"#,
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let page = block_on(gitea.pull_requests(
        "t",
        "ada/engine",
        &query(
            StateFilter::Closed,
            "crash label:bug label:ui milestone:v1.0 author:grace",
        ),
    ))
    .unwrap();
    // Gitea keeps one with any of the labels; the filter wants both.
    let got: Vec<_> = page.items.iter().map(|p| (p.number, p.state)).collect();
    assert_eq!(got, [(12, ItemState::Merged)]);
    assert_eq!(page.items[0].head, "");
    let full = block_on(gitea.pull_request("t", "ada/engine", 12)).unwrap();
    assert_eq!(full.head, "fix/crash");
    assert_eq!(full.head_fork.as_deref(), Some("grace/engine"));
    assert!(client.finished());
}

#[test]
fn bitbucket_searches_with_escaped_bbql() {
    let q = r#"(state = "OPEN" OR state = "MERGED" OR state = "DECLINED" OR state = "SUPERSEDED") AND (title ~ "\"hi\\" OR description ~ "\"hi\\") AND (author.nickname ~ "ada" OR author.display_name ~ "ada")"#;
    let client = Recorded::new(vec![(
        Method::Get,
        &format!(
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests?pagelen=50&sort=-updated_on&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED&q={}",
            percent_encode(q)
        ),
        json(
            200,
            r#"{"values":[{"id":12,"title":"\"hi\\","description":"","author":{"display_name":"Ada Lovelace","nickname":"ada"},
   "state":"MERGED","source":{"branch":{"name":"hi"},"repository":{"full_name":"analytical/engine"}},
   "destination":{"branch":{"name":"main"}},"comment_count":0,"created_on":"2023-11-01T09:00:00.000000+00:00",
   "updated_on":"2023-11-02T09:00:00.000000+00:00","links":{"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/12"}}}],"next":null}"#,
        ),
    )]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.searches_items(ItemKind::PullRequest));
    assert!(!bitbucket.searches_items(ItemKind::Issue));
    let page = block_on(bitbucket.pull_requests(
        "t",
        "analytical/engine",
        &query(StateFilter::All, r#""hi\ author:ada"#),
    ))
    .unwrap();
    assert_eq!(page.items[0].state, ItemState::Merged);
    // Bitbucket's pull requests have no labels: nothing is asked.
    let none = block_on(bitbucket.pull_requests(
        "t",
        "analytical/engine",
        &query(StateFilter::All, "label:bug"),
    ))
    .unwrap();
    assert_eq!(none.items.len(), 0);
    assert!(client.finished());
}

const PROJECT: &str = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis";
const TYPES: &str = r#"{"count":1,"value":[
 {"name":"Issue","referenceName":"Microsoft.VSTS.WorkItemTypes.Issue","isDisabled":false,"states":[{"name":"To Do","color":"b2b2b2","category":"Proposed"},{"name":"Done","color":"339933","category":"Completed"}]}
]}"#;

#[test]
fn azure_devops_searches_work_items_with_wiql_but_not_pull_requests() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{PROJECT}/wit/workitemtypes?api-version=7.1"),
            json(200, TYPES),
        ),
        (
            Method::Post,
            &format!("{PROJECT}/wit/wiql?$top=200&api-version=7.1"),
            json(200, r#"{"queryType":"flat","workItems":[]}"#),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.searches_items(ItemKind::Issue));
    assert!(!azure.searches_items(ItemKind::PullRequest));
    let page = block_on(azure.issues(
        "pat",
        "fabrikam/Fiber Cloud/app",
        &query(StateFilter::Closed, "it's' author:o'neil label:auth"),
    ))
    .unwrap();
    assert_eq!(page.items.len(), 0);
    let sent: serde_json::Value = serde_json::from_slice(&client.requests()[1].body).unwrap();
    let wiql = sent["query"].as_str().unwrap();
    assert!(
        wiql.contains(
            "[System.State] IN ('Done') AND [System.Title] CONTAINS 'it''s''' \
             AND [System.CreatedBy] CONTAINS 'o''neil' AND [System.Tags] CONTAINS 'auth' ORDER BY"
        ),
        "{wiql}"
    );
    // A milestone, which work items don't have here, asks nothing.
    let none = block_on(azure.issues(
        "pat",
        "fabrikam/Fiber Cloud/app",
        &query(StateFilter::All, "milestone:1.0"),
    ));
    assert_eq!(none.unwrap().items.len(), 0);
    assert!(client.finished());
}

/// A name half typed after `author:` is no user yet: GitHub refuses the
/// search and Gitea can't find the user, and neither is a failure.
#[test]
fn an_unknown_author_finds_nothing() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!(
                "https://api.github.com/search/issues?q={}&sort=updated&order=desc&per_page=50",
                percent_encode(r#"repo:ada/engine is:pr is:open in:title,body author:"gra""#)
            ),
            json(
                422,
                r#"{"message":"Validation Failed","errors":[{"message":"The listed users cannot be searched either because the users do not exist or you do not have permission to view the users.","resource":"Search","field":"q","code":"invalid"}],"status":"422"}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/issues?state=open&type=issues&limit=50&created_by=gra",
            json(
                404,
                r#"{"message":"user does not exist [uid: 0, name: gra]","url":""}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let page =
        block_on(github.pull_requests("t", "ada/engine", &query(StateFilter::Open, "author:gra")))
            .unwrap();
    assert_eq!((page.items.len(), page.next), (0, None));
    let gitea = Gitea::new(&client, "codeberg.org");
    let page =
        block_on(gitea.issues("t", "ada/engine", &query(StateFilter::Open, "author:gra"))).unwrap();
    assert_eq!((page.items.len(), page.next), (0, None));
    assert!(client.finished());
}

/// Gitea drops a milestone it doesn't know from the query and answers
/// with every issue, so the results are checked against it.
#[test]
fn gitea_keeps_only_the_milestone_asked_for() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://codeberg.org/api/v1/repos/ada/engine/issues?state=open&type=issues&limit=50&milestones=v2",
        json(
            200,
            r#"[
 {"id":1,"number":1,"title":"One","body":"","user":{"id":2,"login":"grace"},"state":"open","labels":[],
  "milestone":{"id":1,"title":"v1.0","due_on":null},"comments":0,"created_at":"2023-01-01T09:00:00Z",
  "updated_at":"2023-01-02T09:00:00Z","html_url":"https://codeberg.org/ada/engine/issues/1"},
 {"id":2,"number":2,"title":"Two","body":"","user":{"id":2,"login":"grace"},"state":"open","labels":[],
  "comments":0,"created_at":"2023-01-01T09:00:00Z","updated_at":"2023-01-02T09:00:00Z",
  "html_url":"https://codeberg.org/ada/engine/issues/2"}
]"#,
        ),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let page = block_on(gitea.issues("t", "ada/engine", &query(StateFilter::Open, "milestone:v2")))
        .unwrap();
    assert_eq!(page.items.len(), 0);
    assert!(client.finished());
}
