//! Merging with a chosen commit message, deleting the branch and a head
//! commit the merge is for; moving a pull request onto another base; and
//! reading long conversations a page at a time.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, Error, GitHub, GitLab, Gitea, ItemEdit, ItemKind, MergeMethod,
    MergeOptions, Method, Provider,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

fn github_pull(head_repo: &str) -> String {
    format!(
        r#"{{"number":7,"title":"Speed up","body":"","user":{{"login":"ada"}},"state":"open","draft":false,"merged_at":null,"head":{{"ref":"fast/path","sha":"abc123","repo":{{"full_name":"{head_repo}"}}}},"base":{{"ref":"main","sha":"def456","repo":{{"full_name":"ada/engine"}}}},"labels":[],"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-10T09:00:00Z","html_url":"https://github.com/ada/engine/pull/7"}}"#
    )
}

fn options(method: MergeMethod) -> MergeOptions {
    MergeOptions {
        method,
        title: Some("Speed up (#7)".into()),
        message: Some("* Cache\n* Inline".into()),
        delete_branch: Some(true),
        expected_head: Some("abc123".into()),
    }
}

fn body(client: &Recorded, i: usize) -> serde_json::Value {
    serde_json::from_slice(&client.requests()[i].body).unwrap()
}

#[test]
fn github_merges_with_a_message_for_the_head_shown_then_deletes_the_branch() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7",
            json(200, &github_pull("ada/engine")),
        ),
        (
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/merge",
            json(200, r#"{"merged":true}"#),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/git/ref/heads/fast/path",
            json(
                200,
                r#"{"ref":"refs/heads/fast/path","object":{"sha":"abc123"}}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls?state=open&base=fast%2Fpath&per_page=1",
            json(200, "[]"),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls?state=open&head=ada%3Afast%2Fpath&per_page=1",
            json(200, "[]"),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/git/refs/heads/fast/path",
            json(204, ""),
        ),
    ]);
    let github = GitHub::new(&client);
    let note =
        block_on(github.merge_pull_request("t", "ada/engine", 7, &options(MergeMethod::Squash)))
            .unwrap();
    assert_eq!(note, None);
    let sent = body(&client, 1);
    assert_eq!(sent["merge_method"], "squash");
    assert_eq!(sent["commit_title"], "Speed up (#7)");
    assert_eq!(sent["commit_message"], "* Cache\n* Inline");
    assert_eq!(sent["sha"], "abc123");
    assert!(client.finished());
}

#[test]
fn github_keeps_a_branch_that_moved_on_or_that_other_pull_requests_use() {
    let merge = || {
        vec![
            (
                Method::Get,
                "https://api.github.com/repos/ada/engine/pulls/7",
                json(200, &github_pull("ada/engine")),
            ),
            (
                Method::Put,
                "https://api.github.com/repos/ada/engine/pulls/7/merge",
                json(200, r#"{"merged":true}"#),
            ),
        ]
    };
    // Pushed to since the merge (or another branch of the same name, when
    // the fork it came from is gone).
    let mut moved = merge();
    moved.push((
        Method::Get,
        "https://api.github.com/repos/ada/engine/git/ref/heads/fast/path",
        json(200, r#"{"object":{"sha":"fff999"}}"#),
    ));
    let client = Recorded::new(moved);
    let note = block_on(GitHub::new(&client).merge_pull_request(
        "t",
        "ada/engine",
        7,
        &options(MergeMethod::Squash),
    ))
    .unwrap();
    assert!(note.unwrap().contains("wasn't deleted"));
    assert!(client.finished());

    // Another open pull request merges into it: deleting would close it.
    let mut stacked = merge();
    stacked.push((
        Method::Get,
        "https://api.github.com/repos/ada/engine/git/ref/heads/fast/path",
        json(200, r#"{"object":{"sha":"abc123"}}"#),
    ));
    stacked.push((
        Method::Get,
        "https://api.github.com/repos/ada/engine/pulls?state=open&base=fast%2Fpath&per_page=1",
        json(200, r#"[{"number":8}]"#),
    ));
    let client = Recorded::new(stacked);
    let note = block_on(GitHub::new(&client).merge_pull_request(
        "t",
        "ada/engine",
        7,
        &options(MergeMethod::Squash),
    ))
    .unwrap();
    assert!(note.unwrap().contains("other open pull requests"));
    assert!(client.finished());
}

#[test]
fn github_leaves_a_forks_branch_and_says_when_the_head_moved() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7",
            json(200, &github_pull("grace/engine")),
        ),
        (
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/merge",
            json(200, r#"{"merged":true}"#),
        ),
        (
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/merge",
            json(
                409,
                r#"{"message":"Head branch was modified. Review and try the merge again."}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    // A rebase writes no commit of its own.
    let rebase = options(MergeMethod::Rebase);
    assert_eq!(
        block_on(github.merge_pull_request("t", "ada/engine", 7, &rebase)),
        Ok(None)
    );
    let sent = body(&client, 1);
    assert!(sent.get("commit_title").is_none());
    assert!(sent.get("commit_message").is_none());
    let moved = MergeOptions {
        delete_branch: Some(false),
        ..options(MergeMethod::Merge)
    };
    assert_eq!(
        block_on(github.merge_pull_request("t", "ada/engine", 7, &moved)),
        Err(Error::HeadMoved)
    );
    assert!(client.finished());
}

#[test]
fn github_merges_once_checks_pass_and_queues_for_the_head_shown() {
    let found = r#"{"data":{"repository":{"pullRequest":{"id":"PR_7"}}}}"#;
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, found),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"enablePullRequestAutoMerge":{"clientMutationId":null}}}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(200, found),
        ),
        (
            Method::Post,
            "https://api.github.com/graphql",
            json(
                200,
                r#"{"data":{"enqueuePullRequest":{"mergeQueueEntry":{"position":1}}}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let auto = options(MergeMethod::Squash);
    block_on(github.set_auto_merge("t", "ada/engine", 7, Some(&auto))).unwrap();
    let sent = body(&client, 1);
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("commitHeadline: $headline")
    );
    assert_eq!(sent["variables"]["headline"], "Speed up (#7)");
    assert_eq!(sent["variables"]["body"], "* Cache\n* Inline");
    assert_eq!(sent["variables"]["head"], "abc123");
    block_on(github.enqueue_pull_request("t", "ada/engine", 7, Some("abc123"))).unwrap();
    let sent = body(&client, 3);
    assert!(
        sent["query"]
            .as_str()
            .unwrap()
            .contains("expectedHeadOid: $head")
    );
    assert_eq!(sent["variables"]["head"], "abc123");
    assert!(client.finished());
}

#[test]
fn gitlab_sends_the_squash_message_and_removes_the_source_branch() {
    let client = Recorded::new(vec![
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(200, r#"{"iid":4}"#),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(200, r#"{"iid":4}"#),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(
                409,
                r#"{"message":"SHA does not match HEAD of source branch: def"}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    block_on(gitlab.merge_pull_request("t", "team/engine", 4, &options(MergeMethod::Squash)))
        .unwrap();
    let sent = body(&client, 0);
    assert_eq!(sent["squash"], true);
    assert_eq!(
        sent["squash_commit_message"],
        "Speed up (#7)\n\n* Cache\n* Inline"
    );
    assert!(sent.get("merge_commit_message").is_none());
    assert_eq!(sent["should_remove_source_branch"], true);
    assert_eq!(sent["sha"], "abc123");

    block_on(gitlab.set_auto_merge("t", "team/engine", 4, Some(&options(MergeMethod::Merge))))
        .unwrap();
    let sent = body(&client, 1);
    assert_eq!(sent["auto_merge"], true);
    assert_eq!(
        sent["merge_commit_message"],
        "Speed up (#7)\n\n* Cache\n* Inline"
    );

    assert_eq!(
        block_on(gitlab.merge_pull_request("t", "team/engine", 4, &options(MergeMethod::Merge))),
        Err(Error::HeadMoved)
    );
    assert!(client.finished());
}

#[test]
fn gitea_names_the_title_message_branch_and_head() {
    let url = "https://codeberg.org/api/v1/repos/ada/engine/pulls/5/merge";
    let client = Recorded::new(vec![
        (Method::Post, url, json(200, "")),
        (Method::Post, url, json(200, "")),
        (
            Method::Post,
            url,
            json(409, r#"{"message":"head out of date","url":""}"#),
        ),
        (
            Method::Post,
            url,
            json(409, r#"{"message":"merge failed because of conflict"}"#),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    block_on(gitea.merge_pull_request("t", "ada/engine", 5, &options(MergeMethod::Squash)))
        .unwrap();
    let sent = body(&client, 0);
    assert_eq!(sent["Do"], "squash");
    assert_eq!(sent["MergeTitleField"], "Speed up (#7)");
    assert_eq!(sent["MergeMessageField"], "* Cache\n* Inline");
    assert_eq!(sent["delete_branch_after_merge"], true);
    assert_eq!(sent["head_commit_id"], "abc123");
    // Unticked is sent too, so the repository's own default doesn't
    // decide instead.
    let keep = MergeOptions {
        delete_branch: Some(false),
        ..MergeOptions::new(MergeMethod::Merge)
    };
    block_on(gitea.merge_pull_request("t", "ada/engine", 5, &keep)).unwrap();
    assert_eq!(
        body(&client, 1),
        serde_json::json!({ "Do": "merge", "delete_branch_after_merge": false })
    );
    assert_eq!(
        block_on(gitea.merge_pull_request("t", "ada/engine", 5, &options(MergeMethod::Merge))),
        Err(Error::HeadMoved)
    );
    assert_eq!(
        block_on(gitea.merge_pull_request("t", "ada/engine", 5, &options(MergeMethod::Merge))),
        Err(Error::Rejected("merge failed because of conflict".into()))
    );
    assert!(client.finished());
}

#[test]
fn bitbucket_checks_the_head_then_sends_the_message_and_closes_the_branch() {
    let pull = "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12";
    let current = |hash: &str| {
        json(
            200,
            &format!(r#"{{"id":12,"source":{{"commit":{{"hash":"{hash}"}}}}}}"#),
        )
    };
    let merge = format!("{pull}/merge");
    let client = Recorded::new(vec![
        (Method::Get, pull, current("abc123")),
        (Method::Post, &merge, json(200, r#"{"id":12}"#)),
        (Method::Get, pull, current("fff999")),
    ]);
    let bitbucket = Bitbucket::new(&client);
    block_on(bitbucket.merge_pull_request(
        "t",
        "analytical/engine",
        12,
        &options(MergeMethod::Merge),
    ))
    .unwrap();
    let sent = body(&client, 1);
    assert_eq!(sent["merge_strategy"], "merge_commit");
    assert_eq!(sent["message"], "Speed up (#7)\n\n* Cache\n* Inline");
    assert_eq!(sent["close_source_branch"], true);
    assert_eq!(
        block_on(bitbucket.merge_pull_request(
            "t",
            "analytical/engine",
            12,
            &options(MergeMethod::Merge)
        )),
        Err(Error::HeadMoved)
    );
    assert!(client.finished());
}

#[test]
fn moves_a_pull_request_onto_another_base() {
    let base = ItemEdit {
        base: Some("release".into()),
        ..ItemEdit::default()
    };
    let client = Recorded::new(vec![
        (
            Method::Patch,
            "https://api.github.com/repos/ada/engine/pulls/7",
            json(200, &github_pull("ada/engine")),
        ),
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4",
            json(200, r#"{"iid":4}"#),
        ),
        (
            Method::Patch,
            "https://codeberg.org/api/v1/repos/ada/engine/pulls/5",
            json(201, "{}"),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12",
            json(
                200,
                r#"{"id":12,"title":"Tabs","description":"","destination":{"branch":{"name":"main"}},"reviewers":[{"uuid":"{u1}"}]}"#,
            ),
        ),
        (
            Method::Put,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12",
            json(200, "{}"),
        ),
    ]);
    let kind = ItemKind::PullRequest;
    block_on(GitHub::new(&client).edit_item("t", "ada/engine", kind, 7, &base)).unwrap();
    assert_eq!(body(&client, 0), serde_json::json!({ "base": "release" }));
    block_on(GitLab::new(&client).edit_item("t", "team/engine", kind, 4, &base)).unwrap();
    assert_eq!(
        body(&client, 1),
        serde_json::json!({ "target_branch": "release" })
    );
    block_on(Gitea::new(&client, "codeberg.org").edit_item("t", "ada/engine", kind, 5, &base))
        .unwrap();
    assert_eq!(body(&client, 2), serde_json::json!({ "base": "release" }));
    block_on(Bitbucket::new(&client).edit_item("t", "analytical/engine", kind, 12, &base)).unwrap();
    let sent = body(&client, 4);
    assert_eq!(sent["destination"]["branch"]["name"], "release");
    assert_eq!(sent["title"], "Tabs");
    assert_eq!(sent["reviewers"][0]["uuid"], "{u1}");
    assert!(client.finished());
}

fn github_comment(id: u64) -> String {
    format!(
        r#"{{"id":{id},"body":"Comment {id}","user":{{"login":"grace","type":"User"}},"created_at":"2026-11-10T09:00:00Z","html_url":"https://github.com/ada/engine/pull/7#issuecomment-{id}"}}"#
    )
}

#[test]
fn a_long_conversation_keeps_its_first_page_and_newest() {
    let first = "https://api.github.com/repos/ada/engine/issues/7/comments?per_page=100";
    let page = |n: usize| format!("{first}&page={n}");
    let mut script = vec![(
        Method::Get,
        first.to_owned(),
        with_header(
            json(200, &format!("[{}]", github_comment(1))),
            "Link",
            &format!(r#"<{}>; rel="next", <{}>; rel="last""#, page(2), page(25)),
        ),
    )];
    // Pages 17 to 25: with the first, the ten read.
    for n in 17..=25 {
        script.push((
            Method::Get,
            page(n),
            json(200, &format!("[{}]", github_comment(n as u64))),
        ));
    }
    script.push((
        Method::Get,
        "https://api.github.com/repos/ada/engine/pulls/7/reviews?per_page=100".to_owned(),
        json(200, "[]"),
    ));
    let script: Vec<(Method, &str, _)> = script
        .iter()
        .map(|(m, u, r)| (*m, u.as_str(), r.clone()))
        .collect();
    let client = Recorded::new(script);
    let comments =
        block_on(GitHub::new(&client).comments("t", "ada/engine", ItemKind::PullRequest, 7))
            .unwrap();
    let bodies: Vec<&str> = comments.iter().map(|c| c.body.as_str()).collect();
    assert_eq!(bodies.len(), 10);
    assert_eq!(bodies[0], "Comment 1");
    assert_eq!(bodies[1], "Comment 17");
    assert_eq!(bodies[9], "Comment 25");
    assert!(client.finished());
}

#[test]
fn reads_every_page_of_a_short_list_on_gitlab_and_gitea() {
    let discussions = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/discussions?per_page=100";
    let next = format!("{discussions}&page=2");
    let commits = "https://codeberg.org/api/v1/repos/ada/engine/pulls/5/commits?limit=50";
    let commits_next = format!("{commits}&page=2");
    let client = Recorded::new(vec![
        (
            Method::Get,
            discussions,
            with_header(
                json(200, "[]"),
                "Link",
                &format!(r#"<{next}>; rel="next", <{next}>; rel="last""#),
            ),
        ),
        (Method::Get, &next, json(200, "[]")),
        (
            Method::Get,
            commits,
            with_header(
                json(
                    200,
                    r#"[{"sha":"a1","commit":{"message":"One","author":{"name":"Ada","date":"2026-11-10T09:00:00Z"}},"html_url":"https://codeberg.org/ada/engine/commit/a1"}]"#,
                ),
                "Link",
                &format!(r#"<{commits_next}>; rel="next", <{commits_next}>; rel="last""#),
            ),
        ),
        (
            Method::Get,
            &commits_next,
            json(
                200,
                r#"[{"sha":"b2","commit":{"message":"Two","author":{"name":"Ada","date":"2026-11-11T09:00:00Z"}},"html_url":"https://codeberg.org/ada/engine/commit/b2"}]"#,
            ),
        ),
    ]);
    block_on(GitLab::new(&client).line_comments("t", "team/engine", 4)).unwrap();
    let commits =
        block_on(Gitea::new(&client, "codeberg.org").pull_commits("t", "ada/engine", 5)).unwrap();
    let shas: Vec<&str> = commits.iter().map(|c| c.sha.as_str()).collect();
    assert_eq!(shas, ["a1", "b2"]);
    assert!(client.finished());
}

#[test]
fn reads_what_each_host_does_with_the_branch_by_its_own_setting() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine",
            json(
                200,
                r#"{"full_name":"ada/engine","delete_branch_on_merge":true}"#,
            ),
        ),
        // Shown only to accounts that can push.
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine",
            json(200, r#"{"full_name":"ada/engine"}"#),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4",
            json(200, r#"{"iid":4,"force_remove_source_branch":true}"#),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/5",
            json(200, r#"{"iid":5,"force_remove_source_branch":null}"#),
        ),
        (
            Method::Get,
            "https://codeberg.org/api/v1/repos/ada/engine",
            json(
                200,
                r#"{"full_name":"ada/engine","default_delete_branch_after_merge":true}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12",
            json(200, r#"{"id":12,"close_source_branch":true}"#),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22?api-version=7.1",
            json(
                200,
                r#"{"pullRequestId":22,"status":"active","title":"Speed up","sourceRefName":"refs/heads/fast","targetRefName":"refs/heads/main","creationDate":"2026-11-01T16:28:08Z","createdBy":{"displayName":"Ada"},"completionOptions":{"deleteSourceBranch":true}}"#,
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    assert_eq!(
        block_on(github.deletes_branch_on_merge("t", "ada/engine", 7)),
        Ok(Some(true))
    );
    assert_eq!(
        block_on(github.deletes_branch_on_merge("t", "ada/engine", 7)),
        Ok(None)
    );
    // GitHub's setting deletes the branch whatever the merge asks.
    assert!(!github.keeps_branch_when_asked());
    let gitlab = GitLab::new(&client);
    assert_eq!(
        block_on(gitlab.deletes_branch_on_merge("t", "team/engine", 4)),
        Ok(Some(true))
    );
    assert_eq!(
        block_on(gitlab.deletes_branch_on_merge("t", "team/engine", 5)),
        Ok(Some(false))
    );
    assert!(gitlab.keeps_branch_when_asked());
    let gitea = Gitea::new(&client, "codeberg.org");
    assert_eq!(
        block_on(gitea.deletes_branch_on_merge("t", "ada/engine", 5)),
        Ok(Some(true))
    );
    let bitbucket = Bitbucket::new(&client);
    assert_eq!(
        block_on(bitbucket.deletes_branch_on_merge("t", "analytical/engine", 12)),
        Ok(Some(true))
    );
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert_eq!(
        block_on(azure.deletes_branch_on_merge("t", "fabrikam/Fiber Cloud/app", 22)),
        Ok(Some(true))
    );
    assert!(client.finished());
}

#[test]
fn an_unticked_delete_branch_is_sent_so_the_host_keeps_it() {
    let pull = "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12";
    let client = Recorded::new(vec![
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(200, r#"{"iid":4}"#),
        ),
        (
            Method::Post,
            &format!("{pull}/merge"),
            json(200, r#"{"id":12}"#),
        ),
    ]);
    let keep = MergeOptions {
        delete_branch: Some(false),
        ..MergeOptions::new(MergeMethod::Merge)
    };
    block_on(GitLab::new(&client).merge_pull_request("t", "team/engine", 4, &keep)).unwrap();
    // Left out, the merge request's own "Delete source branch" decides.
    assert_eq!(body(&client, 0)["should_remove_source_branch"], false);
    block_on(Bitbucket::new(&client).merge_pull_request("t", "analytical/engine", 12, &keep))
        .unwrap();
    // Left out, the pull request's own "Close source branch" decides.
    assert_eq!(body(&client, 1)["close_source_branch"], false);
    assert!(client.finished());
}

#[test]
fn a_fork_merge_leaves_its_authors_delete_branch_choice_alone() {
    let pull = "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12";
    let client = Recorded::new(vec![
        (
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(200, r#"{"iid":4}"#),
        ),
        (
            Method::Post,
            &format!("{pull}/merge"),
            json(200, r#"{"id":12}"#),
        ),
    ]);
    // What Bonsai sends for a fork's pull request: no choice of its own.
    let fork = MergeOptions::new(MergeMethod::Merge);
    assert_eq!(fork.delete_branch, None);
    block_on(GitLab::new(&client).merge_pull_request("t", "team/engine", 4, &fork)).unwrap();
    assert!(
        body(&client, 0)
            .get("should_remove_source_branch")
            .is_none()
    );
    block_on(Bitbucket::new(&client).merge_pull_request("t", "analytical/engine", 12, &fork))
        .unwrap();
    assert!(body(&client, 1).get("close_source_branch").is_none());
    assert!(client.finished());
}

#[test]
fn says_why_github_and_gitlab_refuse_a_merge() {
    let merge = |status: u16, body: &str| {
        let client = Recorded::new(vec![(
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/merge",
            json(status, body),
        )]);
        block_on(GitHub::new(&client).merge_pull_request(
            "t",
            "ada/engine",
            7,
            &MergeOptions::new(MergeMethod::Merge),
        ))
        .unwrap_err()
    };
    // GitHub refuses with 405 and says why.
    assert_eq!(
        merge(405, r#"{"message":"Pull Request is not mergeable"}"#),
        Error::Rejected("Pull Request is not mergeable".into())
    );
    assert_eq!(
        merge(
            405,
            r#"{"message":"At least 1 approving review is required by reviewers with write access."}"#
        ),
        Error::Rejected(
            "At least 1 approving review is required by reviewers with write access.".into()
        )
    );
    assert!(matches!(merge(405, ""), Error::Status { status: 405, .. }));

    let merge = |status: u16, body: &str| {
        let client = Recorded::new(vec![(
            Method::Put,
            "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/4/merge",
            json(status, body),
        )]);
        block_on(GitLab::new(&client).merge_pull_request(
            "t",
            "team/engine",
            4,
            &MergeOptions::new(MergeMethod::Merge),
        ))
        .unwrap_err()
    };
    // GitLab puts the status in front of what it says.
    assert_eq!(
        merge(406, r#"{"message":"406 Branch cannot be merged"}"#),
        Error::Rejected("Branch cannot be merged".into())
    );
    // A bare 405 is every other reason it can't merge yet.
    assert!(matches!(
        merge(405, r#"{"message":"405 Method Not Allowed"}"#),
        Error::Rejected(why) if why.starts_with("GitLab won't merge this merge request as it is")
    ));
    assert_eq!(
        merge(422, r#"{"message":"Branch cannot be merged"}"#),
        Error::Rejected("Branch cannot be merged".into())
    );
    assert_eq!(
        merge(
            409,
            r#"{"message":"SHA does not match HEAD of source branch"}"#
        ),
        Error::HeadMoved
    );
}
