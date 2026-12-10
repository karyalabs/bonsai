//! Bitbucket Cloud against responses shaped like the 2.0 API's documented
//! ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, BitbucketCredential, Error, Method, NewRepository, Provider, ProviderKind,
    RepositoryQuery,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn repo(full: &str, private: bool) -> String {
    let (workspace, slug) = full.split_once('/').unwrap();
    format!(
        r#"{{"type":"repository","full_name":"{full}","name":"{slug}","slug":"{slug}","description":"","is_private":{private},"parent":null,"mainbranch":{{"name":"main","type":"branch"}},"updated_on":"2026-11-14T08:30:00.000000+00:00","workspace":{{"slug":"{workspace}"}},"links":{{"html":{{"href":"https://bitbucket.org/{full}"}},"clone":[{{"name":"https","href":"https://ada@bitbucket.org/{full}.git"}},{{"name":"ssh","href":"git@bitbucket.org:{full}.git"}}]}}}}"#
    )
}

const USER: &str = r#"{"type":"user","username":"ada","display_name":"Ada Lovelace","account_id":"5f","links":{"avatar":{"href":"https://avatar.example/ada.png"}}}"#;

#[test]
fn reads_the_user_with_either_credential() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, USER),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, USER),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let oauth = BitbucketCredential::OAuth("oauth-token".into());
    let account = block_on(bitbucket.current_user(&oauth.encode())).unwrap();
    assert_eq!(account.kind, ProviderKind::Bitbucket);
    assert_eq!(
        account.avatar_url.as_deref(),
        Some("https://avatar.example/ada.png")
    );
    assert_eq!(oauth.git_username(&account), "x-token-auth");

    let api = BitbucketCredential::ApiToken {
        email: "ada@example.com".into(),
        token: "ATATT3x".into(),
    };
    block_on(bitbucket.current_user(&api.encode())).unwrap();
    assert_eq!(api.git_username(&account), "ada");
    let requests = client.requests();
    assert_eq!(
        requests[0].header_value("authorization"),
        Some("Bearer oauth-token")
    );
    // base64("ada@example.com:ATATT3x")
    assert_eq!(
        requests[1].header_value("authorization"),
        Some("Basic YWRhQGV4YW1wbGUuY29tOkFUQVRUM3g=")
    );
}

fn repo_at(full: &str, updated_on: &str) -> String {
    repo(full, true).replace("2026-11-14T08:30:00.000000+00:00", updated_on)
}

fn repos(values: &[String], next: Option<&str>) -> String {
    let next = next.map_or_else(String::new, |next| format!(r#""next":"{next}","#));
    format!(
        r#"{{"pagelen":50,"page":1,"size":{},{next}"values":[{}]}}"#,
        values.len(),
        values.join(",")
    )
}

fn workspaces(slugs: &[&str]) -> String {
    let values: Vec<String> = slugs
        .iter()
        .map(|slug| {
            format!(
                r#"{{"type":"workspace_access","administrator":false,"workspace":{{"type":"workspace_base","uuid":"{{0c3a-{slug}}}","slug":"{slug}"}},"links":{{"self":{{"href":"https://api.bitbucket.org/2.0/user/workspaces/{slug}/permission"}}}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"pagelen":100,"page":1,"size":{},"values":[{}]}}"#,
        values.len(),
        values.join(",")
    )
}

const WORKSPACES: &str = "https://api.bitbucket.org/2.0/user/workspaces?pagelen=100";

#[test]
fn lists_searches_and_pages_repositories_across_workspaces() {
    let search = "&q=name%20~%20%22engine%22%20OR%20description%20~%20%22engine%22";
    let ada = format!(
        "https://api.bitbucket.org/2.0/repositories/ada?role=member&sort=-updated_on&pagelen=50{search}"
    );
    let analytical = format!(
        "https://api.bitbucket.org/2.0/repositories/analytical?role=member&sort=-updated_on&pagelen=50{search}"
    );
    let analytical_2 = format!("{analytical}&page=2");
    let client = Recorded::new(vec![
        (
            Method::Get,
            WORKSPACES,
            json(200, &workspaces(&["ada", "analytical"])),
        ),
        (
            Method::Get,
            &ada,
            json(
                200,
                &repos(
                    &[repo_at(
                        "ada/engine-docs",
                        "2026-11-10T09:00:00.000000+00:00",
                    )],
                    None,
                ),
            ),
        ),
        (
            Method::Get,
            &analytical,
            json(
                200,
                &repos(
                    &[
                        repo_at("analytical/engine", "2026-11-14T08:30:00.000000+00:00"),
                        repo_at("analytical/engine-old", "2026-11-01T12:00:00.000000+00:00"),
                    ],
                    Some(&analytical_2),
                ),
            ),
        ),
        (
            Method::Get,
            &analytical_2,
            json(
                200,
                &repos(
                    &[repo_at(
                        "analytical/engine-legacy",
                        "2025-03-02T10:00:00.000000+00:00",
                    )],
                    None,
                ),
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let query = RepositoryQuery {
        search: " engine ".into(),
        cursor: None,
    };
    let page = block_on(bitbucket.repositories("t", &query)).unwrap();
    let names: Vec<&str> = page.items.iter().map(|r| r.full_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "analytical/engine",
            "ada/engine-docs",
            "analytical/engine-old"
        ]
    );
    let engine = &page.items[0];
    assert_eq!(engine.owner, "analytical");
    assert_eq!(
        engine.clone_https,
        "https://bitbucket.org/analytical/engine.git"
    );
    assert_eq!(
        engine.clone_ssh.as_deref(),
        Some("git@bitbucket.org:analytical/engine.git")
    );
    assert_eq!(engine.default_branch.as_deref(), Some("main"));
    assert!(engine.private);
    // Only analytical has more, so only it is asked for the next page.
    let last = block_on(bitbucket.repositories(
        "t",
        &RepositoryQuery {
            cursor: page.next,
            ..RepositoryQuery::default()
        },
    ))
    .unwrap();
    assert_eq!(last.items[0].full_name, "analytical/engine-legacy");
    assert_eq!(last.next, None);
    assert!(client.finished());
}

#[test]
fn shows_a_page_from_each_workspace_then_what_they_have_left() {
    let url = |workspace: &str| {
        format!(
            "https://api.bitbucket.org/2.0/repositories/{workspace}?role=member&sort=-updated_on&pagelen=50"
        )
    };
    let ada_2 = format!("{}&page=2", url("ada"));
    let client = Recorded::new(vec![
        (
            Method::Get,
            WORKSPACES,
            json(200, &workspaces(&["ada", "analytical"])),
        ),
        (
            Method::Get,
            &url("ada"),
            json(
                200,
                &repos(
                    &[repo_at("ada/notes", "2026-11-14T08:00:00.000000+00:00")],
                    Some(&ada_2),
                ),
            ),
        ),
        (
            Method::Get,
            &url("analytical"),
            json(
                200,
                &repos(
                    &[
                        repo_at("analytical/engine", "2026-11-15T08:00:00.000000+00:00"),
                        repo_at("analytical/old", "2026-01-01T08:00:00.000000+00:00"),
                    ],
                    None,
                ),
            ),
        ),
        (
            Method::Get,
            &ada_2,
            json(
                200,
                &repos(
                    &[repo_at("ada/sketches", "2026-11-13T08:00:00.000000+00:00")],
                    None,
                ),
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let first = block_on(bitbucket.repositories("t", &RepositoryQuery::default())).unwrap();
    let names: Vec<&str> = first.items.iter().map(|r| r.full_name.as_str()).collect();
    assert_eq!(names, ["analytical/engine", "ada/notes", "analytical/old"]);
    // Each page of a workspace is read once: the cursor is what's left.
    assert_eq!(first.next.as_deref(), Some(ada_2.as_str()));
    let second = block_on(bitbucket.repositories(
        "t",
        &RepositoryQuery {
            cursor: first.next,
            ..RepositoryQuery::default()
        },
    ))
    .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].full_name, "ada/sketches");
    assert_eq!(second.next, None);
    assert!(client.finished());
}

#[test]
fn reads_past_workspaces_with_nothing_to_show() {
    let slugs: Vec<String> = (1..=21).map(|n| format!("team-{n:02}")).collect();
    let url = |workspace: &str| {
        format!(
            "https://api.bitbucket.org/2.0/repositories/{workspace}?role=member&sort=-updated_on&pagelen=50&q=name%20~%20%22engine%22%20OR%20description%20~%20%22engine%22"
        )
    };
    let urls: Vec<String> = slugs.iter().map(|slug| url(slug)).collect();
    let slugs: Vec<&str> = slugs.iter().map(String::as_str).collect();
    let mut responses = vec![(Method::Get, WORKSPACES, json(200, &workspaces(&slugs)))];
    for url in &urls[..20] {
        responses.push((Method::Get, url, json(200, &repos(&[], None))));
    }
    responses.push((
        Method::Get,
        &urls[20],
        json(200, &repos(&[repo("team-21/engine", true)], None)),
    ));
    let client = Recorded::new(responses);
    let bitbucket = Bitbucket::new(&client);
    let query = RepositoryQuery {
        search: "engine".into(),
        cursor: None,
    };
    // Twenty pages are read at a time; the match in the twenty-first
    // workspace still shows without asking for more.
    let page = block_on(bitbucket.repositories("t", &query)).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].full_name, "team-21/engine");
    assert_eq!(page.next, None);
    assert!(client.finished());
}

#[test]
fn a_workspace_that_refuses_does_not_hide_the_others() {
    let url = |workspace: &str| {
        format!(
            "https://api.bitbucket.org/2.0/repositories/{workspace}?role=member&sort=-updated_on&pagelen=50"
        )
    };
    let sso = r#"{"type":"error","error":{"message":"This workspace requires single sign-on."}}"#;
    let client = Recorded::new(vec![
        (
            Method::Get,
            WORKSPACES,
            json(200, &workspaces(&["locked", "ada"])),
        ),
        (Method::Get, &url("locked"), json(403, sso)),
        (
            Method::Get,
            &url("ada"),
            json(200, &repos(&[repo("ada/notes", false)], None)),
        ),
        // When every workspace refuses, so does the list.
        (Method::Get, WORKSPACES, json(200, &workspaces(&["locked"]))),
        (Method::Get, &url("locked"), json(403, sso)),
        // No workspaces is no repositories, not an error.
        (Method::Get, WORKSPACES, json(200, &workspaces(&[]))),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let page = block_on(bitbucket.repositories("t", &RepositoryQuery::default())).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].full_name, "ada/notes");
    assert_eq!(page.next, None);
    assert_eq!(
        block_on(bitbucket.repositories("t", &RepositoryQuery::default())),
        Err(Error::Rejected(
            "This workspace requires single sign-on.".into()
        ))
    );
    let empty = block_on(bitbucket.repositories("t", &RepositoryQuery::default())).unwrap();
    assert_eq!(empty.items.len(), 0);
    assert_eq!(empty.next, None);
    assert!(client.finished());
}

#[test]
fn refuses_a_cursor_that_is_not_bitbucket_s() {
    let client = Recorded::new(vec![]);
    let bitbucket = Bitbucket::new(&client);
    for cursor in [
        "",
        "https://evil.example/2.0/repositories/ada",
        "https://api.bitbucket.org.evil.example/2.0/repositories/ada",
        "https://api.bitbucket.org/2.0/repositories/ada?page=2\nhttps://evil.example/2.0/repositories/ada",
        "https://api.bitbucket.org/2.0/repositories/ada?page=2\n\nhttps://api.bitbucket.org/2.0/repositories/b",
    ] {
        let query = RepositoryQuery {
            search: String::new(),
            cursor: Some(cursor.to_owned()),
        };
        assert!(matches!(
            block_on(bitbucket.repositories("t", &query)),
            Err(Error::Rejected(_))
        ));
    }
    assert_eq!(client.requests().len(), 0);
}

#[test]
fn creates_repositories_and_lists_workspaces() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user/workspaces?pagelen=100",
            json(
                200,
                r#"{"values":[{"type":"workspace_access","administrator":true,"workspace":{"slug":"ada"}},{"type":"workspace_access","administrator":false,"workspace":{"slug":"analytical"}}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, USER),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/ada/my-app",
            json(200, &repo("ada/my-app", true)),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/my-app",
            json(
                400,
                r#"{"type":"error","error":{"message":"Repository with this Slug and Owner already exists.","fields":{"name":["Repository with this Slug and Owner already exists."]}}}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/ada/gone",
            json(
                404,
                r#"{"type":"error","error":{"message":"Repository ada/gone not found"}}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(401, ""),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert_eq!(
        block_on(bitbucket.workspaces("t")).unwrap(),
        ["ada", "analytical"]
    );
    let mut new = NewRepository {
        name: "My App".into(),
        description: None,
        private: true,
        owner: None,
    };
    let created = block_on(bitbucket.create_repository("t", &new)).unwrap();
    assert_eq!(created.full_name, "ada/my-app");
    let body: serde_json::Value = serde_json::from_slice(&client.requests()[2].body).unwrap();
    assert_eq!(body["scm"], "git");
    assert_eq!(body["is_private"], true);

    new.owner = Some("analytical".into());
    assert!(matches!(
        block_on(bitbucket.create_repository("t", &new)),
        Err(Error::Rejected(message)) if message.contains("already exists")
    ));
    assert_eq!(
        block_on(bitbucket.repository("t", "ada/gone")),
        Err(Error::NotFound)
    );
    assert_eq!(
        block_on(bitbucket.current_user("t")),
        Err(Error::Unauthorized("bitbucket.org".into()))
    );
}

#[test]
fn signs_in_with_oauth() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://bitbucket.org/site/oauth2/access_token",
        json(
            200,
            r#"{"access_token":"bb-access","scopes":"repository account","expires_in":7200,"refresh_token":"bb-refresh","token_type":"bearer"}"#,
        ),
    )]);
    let bitbucket = Bitbucket::new(&client);
    assert_eq!(
        bitbucket.authorize_url("key", "s1"),
        "https://bitbucket.org/site/oauth2/authorize?client_id=key&response_type=code&state=s1"
    );
    let tokens = block_on(bitbucket.exchange_code("key", "secret", "code-1")).unwrap();
    assert_eq!(tokens.refresh_token.as_deref(), Some("bb-refresh"));
    let request = &client.requests()[0];
    // base64("key:secret")
    assert_eq!(
        request.header_value("authorization"),
        Some("Basic a2V5OnNlY3JldA==")
    );
    assert_eq!(
        String::from_utf8(request.body.clone()).unwrap(),
        "grant_type=authorization_code&code=code-1"
    );
}

const MEMBERS: &str = r#"{"pagelen":100,"page":1,"size":3,"values":[
  {"type":"workspace_membership","user":{"type":"user","display_name":"Ada Lovelace","nickname":"ada","uuid":"{a-1}","account_id":"5f","links":{"avatar":{"href":"https://avatar.example/ada.png"}}},"workspace":{"slug":"analytical","type":"workspace"}},
  {"type":"workspace_membership","user":{"type":"user","display_name":"Grace Hopper","nickname":"grace","uuid":"{g-2}","account_id":"6a","links":{"avatar":{"href":"https://avatar.example/grace.png"}}},"workspace":{"slug":"analytical","type":"workspace"}},
  {"type":"workspace_membership","user":{"type":"user","display_name":"Linus","nickname":"linus","uuid":"{l-3}","account_id":"7b","links":{}},"workspace":{"slug":"analytical","type":"workspace"}}]}"#;

const PULL_URL: &str =
    "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12";

const PULL: &str = r#"{"type":"pullrequest","id":12,"title":"Faster sync","description":"Skips unchanged refs.","state":"OPEN","draft":false,
  "close_source_branch":true,"merge_commit":null,
  "author":{"type":"user","display_name":"Ada Lovelace","nickname":"ada","uuid":"{a-1}"},
  "source":{"branch":{"name":"sync"},"commit":{"hash":"abc"},"repository":{"full_name":"analytical/engine"}},
  "destination":{"branch":{"name":"main"},"commit":{"hash":"def"},"repository":{"full_name":"analytical/engine"}},
  "reviewers":[{"type":"user","display_name":"Linus","nickname":"linus","uuid":"{l-3}"}],
  "participants":[{"type":"participant","user":{"display_name":"Linus","nickname":"linus","uuid":"{l-3}"},"role":"REVIEWER","approved":false,"state":null,"participated_on":null}]}"#;

#[test]
fn asks_workspace_members_to_review_keeping_the_reviewers_asked() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/workspaces/analytical/members?pagelen=100",
            json(200, MEMBERS),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/workspaces/analytical/members?pagelen=100",
            json(
                200,
                r#"{"pagelen":100,"page":1,"values":[],"next":"https://api.bitbucket.org/2.0/workspaces/analytical/members?pagelen=100&page=2"}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/workspaces/analytical/members?pagelen=100&page=2",
            json(200, MEMBERS),
        ),
        (Method::Get, PULL_URL, json(200, PULL)),
        (
            Method::Put,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12",
            json(200, "{}"),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_request_reviewers());
    let people = block_on(bitbucket.reviewer_candidates("t", "analytical/engine")).unwrap();
    assert_eq!(
        people
            .iter()
            .map(|p| (p.username.as_str(), p.display_name.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("ada", Some("Ada Lovelace")),
            ("grace", Some("Grace Hopper")),
            ("linus", Some("Linus")),
        ]
    );
    assert_eq!(
        people[1].avatar_url.as_deref(),
        Some("https://avatar.example/grace.png")
    );
    block_on(bitbucket.request_reviewers("t", "analytical/engine", 12, &["Grace".into()])).unwrap();
    let requests = client.requests();
    // Everything the pull request had goes back with the new reviewer.
    let sent: serde_json::Value = serde_json::from_slice(&requests[4].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({
            "title": "Faster sync",
            "description": "Skips unchanged refs.",
            "draft": false,
            "close_source_branch": true,
            "destination": {"branch": {"name": "main"}},
            "reviewers": [{"uuid": "{l-3}"}, {"uuid": "{g-2}"}],
        })
    );
    assert!(client.finished());
}

#[test]
fn says_when_a_nickname_names_two_members() {
    let twins = MEMBERS.replace(r#""nickname":"linus""#, r#""nickname":"Grace""#);
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/workspaces/analytical/members?pagelen=100",
        json(200, &twins),
    )]);
    let error = block_on(Bitbucket::new(&client).request_reviewers(
        "t",
        "analytical/engine",
        12,
        &["grace".into()],
    ))
    .unwrap_err();
    assert!(matches!(error, Error::Rejected(text) if text.contains("More than one")));
    assert!(client.finished());
}

#[test]
fn says_when_a_reviewer_isnt_a_member() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/workspaces/analytical/members?pagelen=100",
        json(200, MEMBERS),
    )]);
    let error = block_on(Bitbucket::new(&client).request_reviewers(
        "t",
        "analytical/engine",
        12,
        &["margaret".into()],
    ))
    .unwrap_err();
    assert!(matches!(error, Error::Rejected(text) if text.contains("margaret")));
}

#[test]
fn marks_pull_requests_draft_and_ready() {
    let url = PULL_URL;
    let client = Recorded::new(vec![
        (Method::Get, url, json(200, PULL)),
        (Method::Put, url, json(200, r#"{"id":12,"draft":true}"#)),
        (Method::Get, url, json(200, PULL)),
        (Method::Put, url, json(200, r#"{"id":12,"draft":false}"#)),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_set_draft());
    assert_eq!(
        block_on(bitbucket.set_draft("t", "analytical/engine", 12, true)).unwrap(),
        None
    );
    block_on(bitbucket.set_draft("t", "analytical/engine", 12, false)).unwrap();
    let requests = client.requests();
    let sent = |i: usize| serde_json::from_slice::<serde_json::Value>(&requests[i].body).unwrap();
    assert_eq!(sent(1)["draft"], true);
    assert_eq!(sent(3)["draft"], false);
    // The reviewers and the title aren't lost with the flag.
    assert_eq!(sent(1)["title"], "Faster sync");
    assert_eq!(sent(1)["reviewers"][0]["uuid"], "{l-3}");
    assert!(client.finished());
}

#[test]
fn forks_into_the_accounts_workspace() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, USER),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user/workspaces?pagelen=100",
            json(
                200,
                r#"{"values":[{"type":"workspace_access","administrator":true,"workspace":{"slug":"ada"}},{"type":"workspace_access","administrator":false,"workspace":{"slug":"analytical"}}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/forks",
            json(
                201,
                &repo("ada/engine", true).replace(
                    r#""parent":null"#,
                    r#""parent":{"type":"repository","full_name":"analytical/engine"}"#,
                ),
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_fork());
    let fork = block_on(bitbucket.fork("t", "analytical/engine")).unwrap();
    assert_eq!(fork.full_name, "ada/engine");
    assert!(fork.fork);
    assert_eq!(fork.clone_https, "https://bitbucket.org/ada/engine.git");
    assert_eq!(
        String::from_utf8_lossy(&client.requests()[2].body),
        r#"{"workspace":{"slug":"ada"}}"#
    );
    assert!(client.finished());
}

#[test]
fn wont_guess_which_workspace_to_fork_into() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, USER),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user/workspaces?pagelen=100",
            json(
                200,
                r#"{"values":[{"workspace":{"slug":"analytical"}},{"workspace":{"slug":"difference"}}]}"#,
            ),
        ),
    ]);
    let error = block_on(Bitbucket::new(&client).fork("t", "analytical/engine")).unwrap_err();
    assert!(matches!(error, Error::Rejected(text) if text.contains("workspaces")));
    assert!(client.finished());
}

#[test]
fn a_workspace_that_could_not_be_reached_is_asked_again() {
    let url = |workspace: &str| {
        format!(
            "https://api.bitbucket.org/2.0/repositories/{workspace}?role=member&sort=-updated_on&pagelen=50"
        )
    };
    let ada_2 = format!("{}&page=2", url("ada"));
    let analytical_2 = format!("{}&page=2", url("analytical"));
    let client = Recorded::new(vec![
        (
            Method::Get,
            WORKSPACES,
            json(200, &workspaces(&["ada", "analytical"])),
        ),
        (
            Method::Get,
            &url("ada"),
            json(
                200,
                &repos(
                    &[repo_at("ada/notes", "2026-11-14T08:00:00.000000+00:00")],
                    Some(&ada_2),
                ),
            ),
        ),
        (
            Method::Get,
            &url("analytical"),
            json(
                200,
                &repos(
                    &[repo_at(
                        "analytical/engine",
                        "2026-11-15T08:00:00.000000+00:00",
                    )],
                    Some(&analytical_2),
                ),
            ),
        ),
        // ada's next page fails once and is asked for again.
        (Method::Get, &ada_2, json(502, "Bad gateway")),
        (
            Method::Get,
            &analytical_2,
            json(
                200,
                &repos(
                    &[repo_at(
                        "analytical/old",
                        "2026-01-01T08:00:00.000000+00:00",
                    )],
                    None,
                ),
            ),
        ),
        (
            Method::Get,
            &ada_2,
            json(
                200,
                &repos(
                    &[repo_at("ada/sketches", "2026-11-13T08:00:00.000000+00:00")],
                    None,
                ),
            ),
        ),
        // When nothing can be reached the list says so.
        (Method::Get, &ada_2, json(502, "Bad gateway")),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let next = |cursor| RepositoryQuery {
        cursor,
        ..RepositoryQuery::default()
    };
    let mut cursor = None;
    let mut shown = Vec::new();
    loop {
        let page = block_on(bitbucket.repositories("t", &next(cursor))).unwrap();
        shown.push(
            page.items
                .iter()
                .map(|r| r.full_name.clone())
                .collect::<Vec<_>>(),
        );
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        shown,
        [
            vec!["analytical/engine", "ada/notes"],
            vec!["analytical/old"],
            vec!["ada/sketches"],
        ]
    );
    assert!(matches!(
        block_on(bitbucket.repositories("t", &next(Some(ada_2.clone())))),
        Err(Error::Status { status: 502, .. })
    ));
    assert!(client.finished());
}

#[test]
fn reads_one_pull_request_as_it_stands_now() {
    // Read again by itself, as after a merge elsewhere: before,
    // Bitbucket answered "not found" without asking.
    let merged = PULL.replace(
        r#""state":"OPEN""#,
        r#""state":"MERGED","created_on":"2026-11-10T09:00:00.000000+00:00","updated_on":"2026-11-12T09:00:00.000000+00:00","comment_count":0,"links":{"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/12"}}"#,
    );
    let client = Recorded::new(vec![(Method::Get, PULL_URL, json(200, &merged))]);
    let pull =
        block_on(Bitbucket::new(&client).pull_request("t", "analytical/engine", 12)).unwrap();
    assert_eq!(pull.number, 12);
    assert_eq!(pull.title, "Faster sync");
    assert_eq!(pull.state, bonsai_providers::ItemState::Merged);
    assert_eq!((pull.head.as_str(), pull.base.as_str()), ("sync", "main"));
    assert!(client.finished());
}
