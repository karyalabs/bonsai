//! Browsing beyond the account's own repositories (starred ones, a search
//! of the whole host, one organization's) against responses shaped like
//! the documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, Error, GitHub, GitLab, Gitea, Method, Provider, RepositoryQuery, RepositoryScope,
};
use futures::executor::block_on;
use recorded::{Offline, Recorded, json, with_header};

fn github_repo(full: &str, stars: u64, language: &str) -> String {
    let (owner, name) = full.split_once('/').unwrap();
    format!(
        r#"{{"id":1296269,"node_id":"MDEwOlJlcG9zaXRvcnkxMjk2MjY5","name":"{name}","full_name":"{full}","owner":{{"login":"{owner}","id":1,"type":"Organization"}},"private":false,"html_url":"https://github.com/{full}","description":"About {name}","fork":false,"url":"https://api.github.com/repos/{full}","clone_url":"https://github.com/{full}.git","ssh_url":"git@github.com:{full}.git","homepage":null,"size":108,"stargazers_count":{stars},"watchers_count":{stars},"language":{language},"forks_count":9,"archived":false,"disabled":false,"open_issues_count":0,"topics":["octocat"],"visibility":"public","default_branch":"main","pushed_at":"2026-11-20T08:00:00Z","created_at":"2020-01-26T19:01:12Z","updated_at":"2026-11-21T09:00:00Z"}}"#
    )
}

fn search(items: &[String]) -> String {
    format!(
        r#"{{"total_count":{},"incomplete_results":false,"items":[{}]}}"#,
        items.len(),
        items.join(",")
    )
}

#[test]
fn github_lists_starred_with_stars_and_language() {
    let next = "https://api.github.com/user/starred?per_page=100&page=2";
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/user/starred?per_page=100",
        with_header(
            json(
                200,
                &format!(
                    "[{},{}]",
                    github_repo("rust-lang/rust", 101_000, r#""Rust""#),
                    github_repo("zed-industries/zed", 52_000, "null")
                ),
            ),
            "Link",
            &format!(r#"<{next}>; rel="next""#),
        ),
    )]);
    let github = GitHub::new(&client);
    assert!(github.can_discover());
    let page = block_on(github.discover_repositories(
        "t",
        &RepositoryScope::Starred,
        &RepositoryQuery::default(),
    ))
    .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].full_name, "rust-lang/rust");
    assert_eq!(page.items[0].owner, "rust-lang");
    assert_eq!(page.items[0].stars, Some(101_000));
    assert_eq!(page.items[0].language.as_deref(), Some("Rust"));
    assert_eq!(page.items[1].language, None);
    assert_eq!(page.next.as_deref(), Some(next));
}

#[test]
fn github_filters_starred_by_the_search_page_by_page() {
    let next = "https://api.github.com/user/starred?per_page=100&page=2";
    let client = Recorded::new(vec![(
        Method::Get,
        next,
        json(
            200,
            &format!(
                "[{},{}]",
                github_repo("rust-lang/rust", 101_000, r#""Rust""#),
                github_repo("zed-industries/zed", 52_000, r#""Rust""#)
            ),
        ),
    )]);
    let github = GitHub::new(&client);
    let query = RepositoryQuery {
        search: "ZED".into(),
        cursor: Some(next.into()),
    };
    let page =
        block_on(github.discover_repositories("t", &RepositoryScope::Starred, &query)).unwrap();
    let names: Vec<_> = page.items.iter().map(|f| f.full_name.as_str()).collect();
    assert_eq!(names, ["zed-industries/zed"]);
    assert_eq!(page.next, None);
}

#[test]
fn github_reads_past_starred_pages_without_a_match() {
    let first = "https://api.github.com/user/starred?per_page=100";
    let second = "https://api.github.com/user/starred?per_page=100&page=2";
    let elsewhere = "https://example.com/user/starred?per_page=100&page=3";
    let client = Recorded::new(vec![
        (
            Method::Get,
            first,
            with_header(
                json(
                    200,
                    &format!("[{}]", github_repo("rust-lang/rust", 101_000, "null")),
                ),
                "Link",
                &format!(r#"<{second}>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            second,
            with_header(
                json(
                    200,
                    &format!("[{}]", github_repo("git/git", 53_000, "null")),
                ),
                "Link",
                &format!(r#"<{elsewhere}>; rel="next""#),
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let query = RepositoryQuery {
        search: "zed".into(),
        cursor: None,
    };
    // Nothing matches on either page; the link off the host isn't followed.
    let page =
        block_on(github.discover_repositories("t", &RepositoryScope::Starred, &query)).unwrap();
    assert_eq!(page.items, []);
    assert_eq!(page.next.as_deref(), Some(elsewhere));
    assert!(client.finished());
    let query = RepositoryQuery {
        search: "zed".into(),
        cursor: page.next,
    };
    assert!(matches!(
        block_on(github.discover_repositories("t", &RepositoryScope::Starred, &query)),
        Err(Error::Rejected(_))
    ));
}

#[test]
fn github_searches_everywhere_by_best_match() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/search/repositories?per_page=50&q=git%20client%20language%3Arust",
        json(
            200,
            &search(&[github_repo("gitui-org/gitui", 19_000, r#""Rust""#)]),
        ),
    )]);
    let github = GitHub::new(&client);
    let query = RepositoryQuery {
        search: " git client language:rust ".into(),
        cursor: None,
    };
    let page =
        block_on(github.discover_repositories("t", &RepositoryScope::Everywhere, &query)).unwrap();
    assert_eq!(page.items[0].full_name, "gitui-org/gitui");
    assert_eq!(page.items[0].stars, Some(19_000));
    assert!(client.finished());
}

#[test]
fn searching_everywhere_needs_a_search() {
    // No request at all: an empty search of a whole host lists nothing.
    let github = GitHub::new(Offline);
    let page = block_on(github.discover_repositories(
        "t",
        &RepositoryScope::Everywhere,
        &RepositoryQuery::default(),
    ))
    .unwrap();
    assert_eq!(page.items, []);
    assert_eq!(page.next, None);
    for page in [
        block_on(GitLab::new(Offline).discover_repositories(
            "t",
            &RepositoryScope::Everywhere,
            &RepositoryQuery::default(),
        )),
        block_on(Gitea::new(Offline, "codeberg.org").discover_repositories(
            "t",
            &RepositoryScope::Everywhere,
            &RepositoryQuery::default(),
        )),
    ] {
        assert_eq!(page.unwrap().items, []);
    }
}

#[test]
fn github_lists_and_searches_one_organization() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/user/orgs?per_page=100",
            json(
                200,
                r#"[{"login":"analytical","id":1,"url":"https://api.github.com/orgs/analytical","description":"Engines"},{"login":"difference","id":2,"url":"https://api.github.com/orgs/difference","description":null}]"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/orgs/analytical/repos?per_page=50&sort=updated",
            json(
                200,
                &format!("[{}]", github_repo("analytical/engine", 12, r#""C""#)),
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/search/repositories?per_page=50&sort=updated&q=mill%20in%3Aname%2Cdescription%20fork%3Atrue%20org%3Aanalytical",
            json(200, &search(&[github_repo("analytical/mill", 3, r#""C""#)])),
        ),
    ]);
    let github = GitHub::new(&client);
    let orgs = block_on(github.organizations("t")).unwrap();
    assert_eq!(orgs, ["analytical", "difference"]);
    let scope = RepositoryScope::Organization("analytical".into());
    let all =
        block_on(github.discover_repositories("t", &scope, &RepositoryQuery::default())).unwrap();
    assert_eq!(all.items[0].full_name, "analytical/engine");
    let query = RepositoryQuery {
        search: "mill".into(),
        cursor: None,
    };
    let found = block_on(github.discover_repositories("t", &scope, &query)).unwrap();
    assert_eq!(found.items[0].name, "mill");
    assert!(client.finished());
}

#[test]
fn github_mine_through_discovery_matches_repositories() {
    let url = "https://api.github.com/user/repos?per_page=50&sort=updated&affiliation=owner,collaborator,organization_member";
    let body = format!("[{}]", github_repo("ada/engine", 4, r#""Rust""#));
    let client = Recorded::new(vec![
        (Method::Get, url, json(200, &body)),
        (Method::Get, url, json(200, &body)),
    ]);
    let github = GitHub::new(&client);
    let found = block_on(github.discover_repositories(
        "t",
        &RepositoryScope::Mine,
        &RepositoryQuery::default(),
    ))
    .unwrap();
    let plain = block_on(github.repositories("t", &RepositoryQuery::default())).unwrap();
    assert_eq!(found.items[0], plain.items[0]);
    assert_eq!(found.items[0].stars, Some(4));
}

fn gitlab_project(path: &str, stars: u64) -> String {
    let (namespace, name) = path.rsplit_once('/').unwrap();
    format!(
        r#"{{"id":4,"description":"About {name}","name":"{name}","name_with_namespace":"{namespace} / {name}","path":"{name}","path_with_namespace":"{path}","created_at":"2020-09-30T13:46:02Z","default_branch":"main","tag_list":[],"topics":[],"ssh_url_to_repo":"git@gitlab.com:{path}.git","http_url_to_repo":"https://gitlab.com/{path}.git","web_url":"https://gitlab.com/{path}","readme_url":null,"forks_count":0,"avatar_url":null,"star_count":{stars},"last_activity_at":"2026-11-12T10:00:00.000Z","namespace":{{"id":9,"name":"{namespace}","path":"{namespace}","kind":"group","full_path":"{namespace}","parent_id":null}},"visibility":"public","archived":false}}"#
    )
}

#[test]
fn gitlab_lists_starred_searches_everywhere_and_one_group() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects?starred=true&order_by=last_activity_at&sort=desc&per_page=50&search=runner",
            json(
                200,
                &format!("[{}]", gitlab_project("gitlab-org/gitlab-runner", 2_400)),
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects?order_by=star_count&sort=desc&per_page=50&search=inkscape",
            json(
                200,
                &format!("[{}]", gitlab_project("inkscape/inkscape", 3_100)),
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/groups?min_access_level=10&order_by=path&per_page=100",
            json(
                200,
                r#"[{"id":5,"web_url":"https://gitlab.com/groups/analytical","name":"Analytical","path":"analytical","description":"","visibility":"private","full_name":"Analytical","full_path":"analytical","parent_id":null},{"id":6,"web_url":"https://gitlab.com/groups/analytical/mills","name":"Mills","path":"mills","description":"","visibility":"private","full_name":"Analytical / Mills","full_path":"analytical/mills","parent_id":5}]"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/groups/analytical%2Fmills/projects?include_subgroups=true&order_by=last_activity_at&sort=desc&per_page=50",
            json(
                200,
                &format!("[{}]", gitlab_project("analytical/mills/store", 0)),
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_discover());
    let query = RepositoryQuery {
        search: "runner".into(),
        cursor: None,
    };
    let starred =
        block_on(gitlab.discover_repositories("t", &RepositoryScope::Starred, &query)).unwrap();
    assert_eq!(starred.items[0].full_name, "gitlab-org/gitlab-runner");
    assert_eq!(starred.items[0].stars, Some(2_400));
    assert_eq!(starred.items[0].language, None);

    let query = RepositoryQuery {
        search: "inkscape".into(),
        cursor: None,
    };
    let everywhere =
        block_on(gitlab.discover_repositories("t", &RepositoryScope::Everywhere, &query)).unwrap();
    assert!(!everywhere.items[0].private);

    let groups = block_on(gitlab.organizations("t")).unwrap();
    assert_eq!(groups, ["analytical", "analytical/mills"]);
    let group = block_on(gitlab.discover_repositories(
        "t",
        &RepositoryScope::Organization(groups[1].clone()),
        &RepositoryQuery::default(),
    ))
    .unwrap();
    assert_eq!(group.items[0].owner, "analytical/mills");
    assert!(client.finished());
}

const GITEA: &str = "https://codeberg.org/api/v1";

fn gitea_repo(full: &str, stars: u64, language: &str) -> String {
    let (owner, name) = full.split_once('/').unwrap();
    format!(
        r#"{{"id":12,"owner":{{"id":3,"login":"{owner}","full_name":"","email":"","avatar_url":"https://codeberg.org/avatars/3","username":"{owner}"}},"name":"{name}","full_name":"{full}","description":"About {name}","empty":false,"private":false,"fork":false,"template":false,"parent":null,"mirror":false,"size":1024,"language":"{language}","languages_url":"https://codeberg.org/api/v1/repos/{full}/languages","html_url":"https://codeberg.org/{full}","url":"https://codeberg.org/api/v1/repos/{full}","ssh_url":"ssh://git@codeberg.org/{full}.git","clone_url":"https://codeberg.org/{full}.git","website":"","stars_count":{stars},"forks_count":2,"watchers_count":5,"open_issues_count":1,"default_branch":"main","archived":false,"created_at":"2022-01-01T00:00:00Z","updated_at":"2026-11-28T09:00:00Z"}}"#
    )
}

fn gitea_search(items: &[String]) -> String {
    format!(r#"{{"ok":true,"data":[{}]}}"#, items.join(","))
}

const GITEA_USER: &str = r#"{"id":7,"login":"ada","full_name":"Ada Lovelace","avatar_url":"https://codeberg.org/avatars/7"}"#;

#[test]
fn gitea_lists_and_searches_starred() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/user/starred?limit=50",
            json(
                200,
                &format!("[{}]", gitea_repo("forgejo/forgejo", 2_900, "Go")),
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/user",
            json(200, GITEA_USER),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/search?q=forge&starredBy=7&sort=updated&order=desc&limit=50",
            json(
                200,
                &gitea_search(&[gitea_repo("forgejo/forgejo", 2_900, "Go")]),
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_discover());
    let page = block_on(gitea.discover_repositories(
        "t",
        &RepositoryScope::Starred,
        &RepositoryQuery::default(),
    ))
    .unwrap();
    assert_eq!(page.items[0].full_name, "forgejo/forgejo");
    assert_eq!(page.items[0].stars, Some(2_900));
    assert_eq!(page.items[0].language.as_deref(), Some("Go"));
    let query = RepositoryQuery {
        search: "forge".into(),
        cursor: None,
    };
    let found =
        block_on(gitea.discover_repositories("t", &RepositoryScope::Starred, &query)).unwrap();
    assert_eq!(found.items.len(), 1);
    assert!(client.finished());
}

#[test]
fn gitea_searches_everywhere_and_one_organization() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/search?q=pages&includeDesc=true&sort=updated&order=desc&limit=50",
            with_header(
                json(
                    200,
                    &gitea_search(&[gitea_repo("Codeberg/pages-server", 340, "Go")]),
                ),
                "Link",
                &format!(r#"<{GITEA}/repos/search?q=pages&page=2>; rel="next""#),
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/user/orgs?limit=50",
            // Older servers send only `username`; newer ones `name` too.
            json(
                200,
                r#"[{"id":40,"name":"Codeberg","full_name":"Codeberg e.V.","avatar_url":"","description":"","website":"","location":"","visibility":"public","username":"Codeberg"},{"id":41,"full_name":"","avatar_url":"","visibility":"limited","username":"analytical"}]"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/orgs/Codeberg/repos?limit=50",
            json(
                200,
                &format!("[{}]", gitea_repo("Codeberg/Community", 900, "")),
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/orgs/Codeberg",
            json(
                200,
                r#"{"id":40,"name":"Codeberg","full_name":"Codeberg e.V.","avatar_url":"","description":"","website":"","location":"","visibility":"public","username":"Codeberg"}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/search?q=pages&uid=40&exclusive=true&sort=updated&order=desc&limit=50",
            json(
                200,
                &gitea_search(&[gitea_repo("Codeberg/pages-server", 340, "Go")]),
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let query = RepositoryQuery {
        search: "pages".into(),
        cursor: None,
    };
    let everywhere =
        block_on(gitea.discover_repositories("t", &RepositoryScope::Everywhere, &query)).unwrap();
    assert_eq!(
        everywhere.items[0].clone_ssh.as_deref(),
        Some("ssh://git@codeberg.org/Codeberg/pages-server.git")
    );
    assert!(everywhere.next.is_some());

    let orgs = block_on(gitea.organizations("t")).unwrap();
    assert_eq!(orgs, ["Codeberg", "analytical"]);
    let scope = RepositoryScope::Organization("Codeberg".into());
    let all =
        block_on(gitea.discover_repositories("t", &scope, &RepositoryQuery::default())).unwrap();
    assert_eq!(all.items[0].language, None, "an empty language is none");
    let found = block_on(gitea.discover_repositories("t", &scope, &query)).unwrap();
    assert_eq!(found.items[0].name, "pages-server");
    assert!(client.finished());
}

#[test]
fn bitbucket_lists_only_its_own_repositories() {
    let bitbucket = Bitbucket::new(Offline);
    assert!(!bitbucket.can_discover());
    assert_eq!(block_on(bitbucket.organizations("t")), Ok(Vec::new()));
    let starred = block_on(bitbucket.discover_repositories(
        "t",
        &RepositoryScope::Starred,
        &RepositoryQuery::default(),
    ));
    assert!(matches!(starred, Err(Error::Rejected(_))));
}
