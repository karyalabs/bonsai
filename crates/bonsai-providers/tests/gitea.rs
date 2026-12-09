//! Gitea and Forgejo against recorded API answers.

mod recorded;

use bonsai_providers::{
    CheckState, Error, FileChange, Gitea, ItemEdit, ItemKind, ItemQuery, ItemState, LineTarget,
    MergeMethod, MergeOptions, Method, NewPullRequest, Provider, ProviderKind, RepositoryQuery,
    StateFilter, Verdict,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

const API: &str = "https://codeberg.org/api/v1";

fn repo(name: &str) -> String {
    format!(
        r#"{{"full_name":"ada/{name}","name":"{name}","owner":{{"login":"ada"}},"description":"","private":true,"fork":false,"archived":false,"default_branch":"main","clone_url":"https://codeberg.org/ada/{name}.git","ssh_url":"git@codeberg.org:ada/{name}.git","html_url":"https://codeberg.org/ada/{name}","updated_at":"2026-11-30T09:00:00Z"}}"#
    )
}

fn pull(number: u64, title: &str, state: &str, merged: bool) -> String {
    format!(
        r##"{{"number":{number},"title":"{title}","body":"About it","user":{{"id":1,"login":"grace","full_name":"Grace Hopper","avatar_url":null}},"state":"{state}","merged":{merged},"head":{{"ref":"feature","sha":"abc{number}","repo":{{"full_name":"ada/engine"}}}},"base":{{"ref":"main","repo":{{"full_name":"ada/engine"}}}},"labels":[{{"id":3,"name":"bug","color":"#EE0701"}}],"comments":2,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://codeberg.org/ada/engine/pulls/{number}"}}"##
    )
}

#[test]
fn signs_in_and_lists_repositories_with_pages() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/user",
            json(
                200,
                r#"{"id":7,"login":"ada","full_name":"Ada Lovelace","avatar_url":"https://codeberg.org/avatars/7"}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/user/repos?limit=50",
            with_header(
                json(200, &format!("[{}]", repo("engine"))),
                "Link",
                r#"<https://codeberg.org/api/v1/user/repos?limit=50&page=2>; rel="next""#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/user",
            json(
                200,
                r#"{"id":7,"login":"ada","full_name":"","avatar_url":null}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/search?q=eng%20ine&uid=7&sort=updated&order=desc&limit=50",
            json(
                200,
                &format!(r#"{{"ok":true,"data":[{}]}}"#, repo("engine")),
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "Codeberg.org/");
    let account = block_on(gitea.current_user("t")).unwrap();
    assert_eq!(account.kind, ProviderKind::Gitea);
    assert_eq!(account.host, "codeberg.org");
    assert_eq!(account.api_url, API);
    assert_eq!(account.display_name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(gitea.git_username(&account), "ada");
    assert_eq!(
        client.requests()[0].header_value("Authorization"),
        Some("token t")
    );

    let page = block_on(gitea.repositories("t", &RepositoryQuery::default())).unwrap();
    assert_eq!(page.items[0].full_name, "ada/engine");
    assert!(page.items[0].private);
    assert_eq!(page.items[0].description, None);
    assert_eq!(
        page.next.as_deref(),
        Some("https://codeberg.org/api/v1/user/repos?limit=50&page=2")
    );

    let found = block_on(gitea.repositories(
        "t",
        &RepositoryQuery {
            search: "eng ine".into(),
            cursor: None,
        },
    ))
    .unwrap();
    assert_eq!(found.items.len(), 1);
    assert!(client.finished());
}

#[test]
fn lists_pull_requests_and_issues() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls?state=all&sort=recentupdate&limit=50",
            json(
                200,
                &format!(
                    "[{},{},{}]",
                    pull(1, "Sync", "open", false),
                    pull(2, "WIP: Tabs", "open", false),
                    pull(3, "Done", "closed", true)
                ),
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/issues?state=open&type=issues&limit=50",
            json(
                200,
                r#"[{"number":4,"title":"Crash","body":null,"user":{"id":2,"login":"grace"},"state":"open","labels":[],"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://codeberg.org/ada/engine/issues/4","pull_request":null}]"#,
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let pulls = block_on(gitea.pull_requests(
        "t",
        "ada/engine",
        &ItemQuery {
            state: StateFilter::All,
            cursor: None,
            search: None,
        },
    ))
    .unwrap()
    .items;
    let states: Vec<ItemState> = pulls.iter().map(|p| p.state).collect();
    assert_eq!(
        states,
        [ItemState::Open, ItemState::Draft, ItemState::Merged]
    );
    assert_eq!(pulls[0].author.name(), "Grace Hopper");
    assert_eq!(pulls[0].head_fork, None);
    assert_eq!(pulls[0].head_sha.as_deref(), Some("abc1"));
    assert_eq!(pulls[0].labels[0].color.as_deref(), Some("ee0701"));

    let issues = block_on(gitea.issues("t", "ada/engine", &ItemQuery::default()))
        .unwrap()
        .items;
    assert_eq!(issues[0].number, 4);
    assert_eq!(issues[0].state, ItemState::Open);
}

#[test]
fn opens_merges_reviews_and_edits() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls",
            json(201, &pull(5, "WIP: Sync", "open", false)),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/5/merge",
            json(200, ""),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/5/reviews",
            json(200, r#"{"id":9,"comments_count":0}"#),
        ),
        (
            Method::Patch,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/5",
            json(201, &pull(5, "Sync", "closed", false)),
        ),
        (
            Method::Patch,
            "https://codeberg.org/api/v1/repos/ada/engine/issues/5",
            json(201, "{}"),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/labels?limit=100",
            json(
                200,
                r#"[{"id":3,"name":"bug","color":"ee0701"},{"id":4,"name":"ui","color":"00aabb"}]"#,
            ),
        ),
        (
            Method::Put,
            "https://codeberg.org/api/v1/repos/ada/engine/issues/5/labels",
            json(200, "[]"),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let created = block_on(gitea.create_pull_request(
        "t",
        "ada/engine",
        &NewPullRequest {
            title: "Sync".into(),
            body: String::new(),
            head: "feature".into(),
            head_repo: None,
            base: "main".into(),
            draft: true,
        },
    ))
    .unwrap();
    assert_eq!(created.state, ItemState::Draft);
    block_on(gitea.merge_pull_request(
        "t",
        "ada/engine",
        5,
        &MergeOptions::new(MergeMethod::Squash),
    ))
    .unwrap();
    block_on(gitea.review("t", "ada/engine", 5, Verdict::Approve, "")).unwrap();
    block_on(gitea.set_open("t", "ada/engine", ItemKind::PullRequest, 5, false)).unwrap();
    block_on(gitea.edit_item(
        "t",
        "ada/engine",
        ItemKind::PullRequest,
        5,
        &ItemEdit {
            title: Some("Sync tabs".into()),
            body: None,
            labels: Some(vec!["ui".into()]),
            base: None,
        },
    ))
    .unwrap();

    let sent: Vec<serde_json::Value> = client
        .requests()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap_or_default())
        .collect();
    assert_eq!(sent[0]["title"], "WIP: Sync");
    assert_eq!(sent[1]["Do"], "squash");
    assert_eq!(sent[2]["event"], "APPROVED");
    assert_eq!(sent[3]["state"], "closed");
    assert_eq!(sent[4]["title"], "Sync tabs");
    assert_eq!(sent[6]["labels"], serde_json::json!([4]));
    assert!(client.finished());
}

#[test]
fn reads_checks_files_and_line_comments() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/commits/abc1/status",
            json(
                200,
                r#"{"state":"pending","statuses":[{"context":"ci / test","status":"success","target_url":"https://ci.example/1"},{"context":"ci / lint","status":"pending","target_url":""},{"context":"deploy","status":"error","target_url":null}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/1/files?limit=100",
            json(
                200,
                r#"[{"filename":"a.rs","status":"changed","additions":1,"deletions":1},{"filename":"b.rs","previous_filename":"old.rs","status":"renamed","additions":0,"deletions":0}]"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/1.diff",
            json(
                200,
                "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/1/reviews?limit=50",
            json(
                200,
                r#"[{"id":9,"comments_count":2},{"id":10,"comments_count":0}]"#,
            ),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/1/reviews/9/comments",
            json(
                200,
                r#"[{"id":21,"path":"a.rs","position":0,"original_position":4,"user":{"id":2,"login":"grace"},"body":"Gone?","created_at":"2026-11-12T09:00:00Z"},{"id":20,"path":"a.rs","position":1,"original_position":0,"user":{"id":2,"login":"grace"},"body":"Why?","created_at":"2026-11-11T09:00:00Z"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/1/reviews",
            json(200, r#"{"id":11,"comments_count":1}"#),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/1/reviews/11/comments",
            json(
                200,
                r#"[{"id":22,"path":"a.rs","position":1,"original_position":0,"user":{"id":1,"login":"ada"},"body":"Nice","created_at":"2026-11-13T09:00:00Z"}]"#,
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let checks = block_on(gitea.checks("t", "ada/engine", "abc1")).unwrap();
    let states: Vec<CheckState> = checks.iter().map(|c| c.state).collect();
    assert_eq!(
        states,
        [
            CheckState::Success,
            CheckState::Pending,
            CheckState::Failure
        ]
    );
    assert_eq!(checks[1].url, None);

    let files = block_on(gitea.changed_files("t", "ada/engine", 1)).unwrap();
    assert_eq!(files[0].change, FileChange::Modified);
    assert_eq!(files[0].patch.as_deref(), Some("@@ -1 +1 @@\n-old\n+new"));
    assert_eq!(files[1].change, FileChange::Renamed);
    assert_eq!(files[1].old_path.as_deref(), Some("old.rs"));
    assert_eq!(files[1].patch, None);

    let comments = block_on(gitea.line_comments("t", "ada/engine", 1)).unwrap();
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0].comment.body, "Why?", "oldest first");
    assert_eq!(comments[0].line, Some(1));
    assert_eq!(comments[1].old_line, Some(4));
    assert_eq!(comments[1].line, None);

    let added = block_on(gitea.add_line_comment(
        "t",
        "ada/engine",
        1,
        "abc1",
        &LineTarget {
            path: "a.rs".into(),
            old_path: None,
            old_line: Some(1),
            new_line: Some(1),
            start: None,
        },
        "Nice",
    ))
    .unwrap();
    assert_eq!(added.line, Some(1));
    let review: serde_json::Value = serde_json::from_slice(&client.requests()[5].body).unwrap();
    assert_eq!(review["event"], "COMMENT");
    assert_eq!(review["comments"][0]["new_position"], 1);
    assert_eq!(review["comments"][0]["old_position"], 0);

    assert!(matches!(
        block_on(gitea.reply_to_thread("t", "ada/engine", 1, "20", "Hi")),
        Err(Error::Rejected(_))
    ));
    assert!(client.finished());
}

#[test]
fn explains_refusals() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://codeberg.org/api/v1/user",
            json(401, r#"{"message":"token is required"}"#),
        ),
        (
            Method::Post,
            "https://codeberg.org/api/v1/user/repos",
            json(
                409,
                r#"{"message":"The repository with the same name already exists."}"#,
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert_eq!(
        block_on(gitea.current_user("t")),
        Err(Error::Unauthorized("codeberg.org".into()))
    );
    let taken = block_on(gitea.create_repository(
        "t",
        &bonsai_providers::NewRepository {
            name: "engine".into(),
            description: None,
            private: true,
            owner: None,
        },
    ));
    assert_eq!(
        taken,
        Err(Error::Rejected(
            "The repository with the same name already exists.".into()
        ))
    );
}

#[test]
fn forks_into_the_account() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://codeberg.org/api/v1/repos/grace/engine/forks",
        json(202, &repo("engine")),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_fork());
    let fork = block_on(gitea.fork("t", "grace/engine")).unwrap();
    assert_eq!(fork.full_name, "ada/engine");
    assert_eq!(fork.clone_https, "https://codeberg.org/ada/engine.git");
    assert!(client.finished());
}
