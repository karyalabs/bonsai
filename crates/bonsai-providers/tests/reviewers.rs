//! Reviewers on each provider: teams, where each review stands, taking a
//! request back, asking again and dismissing a review, against responses
//! shaped like their documented ones.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, Error, GitHub, GitLab, Gitea, ItemQuery, Method, Provider, ReviewState,
    Reviewer, ReviewerStatus,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};
use serde_json::{Value, json as value};

fn body(client: &Recorded, at: usize) -> Value {
    serde_json::from_slice(&client.requests()[at].body).unwrap()
}

fn states(found: &[ReviewerStatus]) -> Vec<(&str, bool, ReviewState, Option<&str>)> {
    found
        .iter()
        .map(|s| {
            (
                s.reviewer.key(),
                s.reviewer.is_team(),
                s.state,
                s.review_id.as_deref(),
            )
        })
        .collect()
}

fn team(slug: &str, name: &str) -> Reviewer {
    Reviewer::Team {
        slug: slug.into(),
        name: name.into(),
    }
}

#[test]
fn github_lists_requested_teams_with_people() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/repos/ada/engine/pulls?state=open&sort=updated&direction=desc&per_page=50",
        json(
            200,
            r#"[{"number":7,"title":"Sync","body":null,"user":{"login":"ada"},"state":"open","draft":false,"merged_at":null,
  "head":{"ref":"sync","repo":{"full_name":"ada/engine"}},"base":{"ref":"main"},
  "requested_reviewers":[{"login":"grace"}],
  "requested_teams":[{"id":1,"name":"Justice League","slug":"justice-league"}],
  "created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/pull/7"}]"#,
        ),
    )]);
    let page =
        block_on(GitHub::new(&client).pull_requests("t", "ada/engine", &ItemQuery::default()))
            .unwrap();
    assert_eq!(
        page.items[0].reviewers,
        [
            Reviewer::from("grace"),
            team("justice-league", "Justice League")
        ]
    );
}

#[test]
fn github_reads_each_reviews_state_and_who_is_asked() {
    let client = Recorded::new(vec![
        // Who is asked comes in pages, each with some people and teams.
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers?per_page=100",
            with_header(
                json(
                    200,
                    r#"{"users":[{"login":"linus","avatar_url":"https://a/linus"}],"teams":[]}"#,
                ),
                "Link",
                r#"<https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers?per_page=100&page=2>; rel="next""#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers?per_page=100&page=2",
            json(
                200,
                r#"{"users":[{"login":"hopper"}],
                    "teams":[{"id":1,"name":"Core","slug":"core"}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/pulls/7/reviews?per_page=100",
            json(
                200,
                r#"[{"id":80,"user":{"login":"grace"},"state":"CHANGES_REQUESTED"},
                    {"id":81,"user":{"login":"linus"},"state":"APPROVED"},
                    {"id":82,"user":{"login":"grace"},"state":"APPROVED"},
                    {"id":83,"user":{"login":"grace"},"state":"COMMENTED"},
                    {"id":84,"user":{"login":"margaret"},"state":"COMMENTED"},
                    {"id":85,"user":{"login":"ada"},"state":"PENDING"},
                    {"id":86,"user":null,"state":"APPROVED"}]"#,
            ),
        ),
    ]);
    let found = block_on(GitHub::new(&client).reviewer_states("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        states(&found),
        [
            // A comment after an approval leaves it approved.
            ("grace", false, ReviewState::Approved, Some("82")),
            // Asked again after approving: waiting on them.
            ("linus", false, ReviewState::Requested, Some("81")),
            ("margaret", false, ReviewState::Commented, Some("84")),
            ("hopper", false, ReviewState::Requested, None),
            ("core", true, ReviewState::Requested, None),
        ]
    );
    assert_eq!(found[3].avatar_url, None);
    assert_eq!(found[4].name(), "Core");
    assert!(client.finished());
}

#[test]
fn github_asks_and_stops_asking_teams_and_people() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/repos/ada/engine/teams?per_page=100",
            json(
                200,
                r#"[{"id":1,"name":"Justice League","slug":"justice-league","permission":"push"}]"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers",
            json(201, "{}"),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers",
            json(200, "{}"),
        ),
        (
            Method::Delete,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers",
            json(200, "{}"),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_request_team_reviews());
    assert!(github.can_remove_reviewers());
    let teams = block_on(github.reviewer_teams("t", "ada/engine")).unwrap();
    assert_eq!(teams, [team("justice-league", "Justice League")]);
    block_on(github.request_reviewers("t", "ada/engine", 7, &["grace".into(), teams[0].clone()]))
        .unwrap();
    assert_eq!(
        body(&client, 1),
        value!({"reviewers": ["grace"], "team_reviewers": ["justice-league"]})
    );
    block_on(github.remove_reviewer("t", "ada/engine", 7, &teams[0])).unwrap();
    // `reviewers` is required even when only a team goes.
    assert_eq!(
        body(&client, 2),
        value!({"reviewers": [], "team_reviewers": ["justice-league"]})
    );
    block_on(github.remove_reviewer("t", "ada/engine", 7, &"grace".into())).unwrap();
    assert_eq!(body(&client, 3), value!({"reviewers": ["grace"]}));
    assert!(client.finished());
}

#[test]
fn github_teams_need_a_scope_the_token_lacks() {
    let refused = with_header(
        with_header(
            json(
                403,
                r#"{"message":"Must have admin rights to Repository."}"#,
            ),
            "X-OAuth-Scopes",
            "read:user",
        ),
        "X-Accepted-OAuth-Scopes",
        "repo",
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/repos/ada/engine/teams?per_page=100",
        refused,
    )]);
    assert_eq!(
        block_on(GitHub::new(&client).reviewer_teams("t", "ada/engine")),
        Err(Error::MissingScope {
            host: "github.com".into(),
            scopes: vec!["repo".into()],
        })
    );
    // A repository a user owns has no teams.
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/repos/ada/engine/teams?per_page=100",
        json(404, r#"{"message":"Not Found"}"#),
    )]);
    assert_eq!(
        block_on(GitHub::new(&client).reviewer_teams("t", "ada/engine")),
        Ok(Vec::new())
    );
}

#[test]
fn github_asks_again_and_dismisses() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers/rerequest",
            json(201, "{}"),
        ),
        // A server without the rerequest endpoint takes the plain request.
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers/rerequest",
            json(404, r#"{"message":"Not Found"}"#),
        ),
        (
            Method::Post,
            "https://api.github.com/repos/ada/engine/pulls/7/requested_reviewers",
            json(201, "{}"),
        ),
        (
            Method::Put,
            "https://api.github.com/repos/ada/engine/pulls/7/reviews/82/dismissals",
            json(200, r#"{"id":82,"state":"DISMISSED"}"#),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_rerequest_reviews());
    assert!(github.can_dismiss_reviews());
    block_on(github.rerequest_review("t", "ada/engine", 7, &"grace".into())).unwrap();
    assert_eq!(body(&client, 0), value!({"reviewers": ["grace"]}));
    block_on(github.rerequest_review("t", "ada/engine", 7, &"grace".into())).unwrap();
    assert_eq!(body(&client, 2), value!({"reviewers": ["grace"]}));
    block_on(github.dismiss_review("t", "ada/engine", 7, "82", "Outdated by the rewrite")).unwrap();
    assert_eq!(
        body(&client, 3),
        value!({"message": "Outdated by the rewrite", "event": "DISMISS"})
    );
    assert!(client.finished());
}

const GITEA: &str = "https://codeberg.org/api/v1/repos/ada/engine";

#[test]
fn gitea_reads_team_requests_and_review_states() {
    let pulls = format!("{GITEA}/pulls/7");
    let reviews = format!("{GITEA}/pulls/7/reviews?limit=50");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &pulls,
            json(
                200,
                r#"{"number":7,"title":"Sync","body":"","user":{"id":1,"login":"ada"},"state":"open","merged":false,
  "head":{"ref":"sync"},"base":{"ref":"main"},"requested_reviewers":[{"id":3,"login":"grace"}],
  "requested_reviewers_teams":[{"id":4,"name":"core"}],
  "created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://codeberg.org/ada/engine/pulls/7"}"#,
            ),
        ),
        (
            Method::Get,
            &reviews,
            json(
                200,
                r#"[{"id":20,"user":{"id":3,"login":"grace","full_name":"Grace Hopper"},"team":null,"state":"REQUEST_REVIEW","dismissed":false},
                    {"id":21,"user":null,"team":{"id":4,"name":"core"},"state":"REQUEST_REVIEW","dismissed":false},
                    {"id":22,"user":{"id":5,"login":"linus"},"team":null,"state":"REQUEST_CHANGES","dismissed":true},
                    {"id":23,"user":{"id":6,"login":"margaret"},"team":null,"state":"APPROVED","dismissed":false},
                    {"id":24,"user":{"id":1,"login":"ada"},"team":null,"state":"PENDING","dismissed":false}]"#,
            ),
        ),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let pull = block_on(gitea.pull_request("t", "ada/engine", 7)).unwrap();
    assert_eq!(
        pull.reviewers,
        [Reviewer::from("grace"), Reviewer::team("core")]
    );
    let found = block_on(gitea.reviewer_states("t", "ada/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        states(&found),
        [
            ("grace", false, ReviewState::Requested, Some("20")),
            ("core", true, ReviewState::Requested, Some("21")),
            ("linus", false, ReviewState::Dismissed, Some("22")),
            ("margaret", false, ReviewState::Approved, Some("23")),
        ]
    );
    assert_eq!(found[0].name(), "Grace Hopper");
    assert!(client.finished());
}

#[test]
fn gitea_asks_removes_asks_again_and_dismisses() {
    let requested = format!("{GITEA}/pulls/7/requested_reviewers");
    let dismissals = format!("{GITEA}/pulls/7/reviews/23/dismissals");
    let teams = format!("{GITEA}/teams");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &teams,
            json(200, r#"[{"id":4,"name":"core","permission":"write"}]"#),
        ),
        (Method::Post, &requested, json(201, "[]")),
        (Method::Delete, &requested, json(204, "")),
        (Method::Post, &requested, json(201, "[]")),
        (Method::Post, &dismissals, json(200, r#"{"id":23}"#)),
    ]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_request_team_reviews());
    assert!(gitea.can_rerequest_reviews() && gitea.can_dismiss_reviews());
    let found = block_on(gitea.reviewer_teams("t", "ada/engine")).unwrap();
    assert_eq!(found, [Reviewer::team("core")]);
    block_on(gitea.request_reviewers("t", "ada/engine", 7, &found)).unwrap();
    assert_eq!(
        body(&client, 1),
        value!({"reviewers": [], "team_reviewers": ["core"]})
    );
    block_on(gitea.remove_reviewer("t", "ada/engine", 7, &"grace".into())).unwrap();
    assert_eq!(body(&client, 2), value!({"reviewers": ["grace"]}));
    block_on(gitea.rerequest_review("t", "ada/engine", 7, &"margaret".into())).unwrap();
    assert_eq!(body(&client, 3), value!({"reviewers": ["margaret"]}));
    block_on(gitea.dismiss_review("t", "ada/engine", 7, "23", "Stale")).unwrap();
    assert_eq!(body(&client, 4), value!({"message": "Stale"}));
    assert!(client.finished());
}

const GITLAB: &str = "https://gitlab.com/api/v4/projects/team%2Fengine/merge_requests/7";

#[test]
fn gitlab_reads_reviewer_states_and_removes_by_id() {
    let reviewers = format!("{GITLAB}/reviewers");
    let client = Recorded::new(vec![
        (
            Method::Get,
            &reviewers,
            json(
                200,
                r#"[{"user":{"id":11,"username":"linus","name":"Linus","avatar_url":null},"state":"unreviewed"},
                    {"user":{"id":12,"username":"grace","name":"Grace Hopper","avatar_url":"https://a/g"},"state":"approved"},
                    {"user":{"id":13,"username":"margaret","name":"Margaret"},"state":"requested_changes"},
                    {"user":{"id":14,"username":"ken","name":"Ken"},"state":"reviewed"}]"#,
            ),
        ),
        // Who approved: Grace, who was asked, and Ada, who wasn't and so
        // isn't among the reviewers.
        (
            Method::Get,
            &format!("{GITLAB}/approvals"),
            json(
                200,
                r#"{"approvals_required":1,"approvals_left":0,"approved_by":[
                    {"user":{"id":12,"username":"grace","name":"Grace Hopper"}},
                    {"user":{"id":15,"username":"ada","name":"Ada Lovelace","avatar_url":null}}]}"#,
            ),
        ),
        (
            Method::Get,
            GITLAB,
            json(
                200,
                r#"{"iid":7,"reviewers":[{"id":11,"username":"linus"},{"id":12,"username":"grace"}]}"#,
            ),
        ),
        (Method::Put, GITLAB, json(200, r#"{"iid":7}"#)),
        // Someone already gone: read, and nothing written back.
        (
            Method::Get,
            GITLAB,
            json(
                200,
                r#"{"iid":7,"reviewers":[{"id":12,"username":"grace"}]}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(!gitlab.can_request_team_reviews());
    assert!(gitlab.can_remove_reviewers());
    assert!(!gitlab.can_dismiss_reviews());
    let found = block_on(gitlab.reviewer_states("t", "team/engine", 7))
        .unwrap()
        .unwrap();
    assert_eq!(
        states(&found),
        [
            ("linus", false, ReviewState::Requested, None),
            ("grace", false, ReviewState::Approved, None),
            ("margaret", false, ReviewState::ChangesRequested, None),
            ("ken", false, ReviewState::Commented, None),
            ("ada", false, ReviewState::Approved, None),
        ]
    );
    assert_eq!(found[1].name(), "Grace Hopper");
    assert_eq!(found[4].name(), "Ada Lovelace");
    // The id is the merge request's own, whatever the case of the name.
    block_on(gitlab.remove_reviewer("t", "team/engine", 7, &"Linus".into())).unwrap();
    assert_eq!(body(&client, 3), value!({"reviewer_ids": [12]}));
    block_on(gitlab.remove_reviewer("t", "team/engine", 7, &"linus".into())).unwrap();
    assert!(client.finished());
    // GitLab asks people only.
    let error = block_on(gitlab.request_reviewers("t", "team/engine", 7, &[Reviewer::team("x")]));
    assert!(matches!(error, Err(Error::Rejected(_))));
}

#[test]
fn gitlab_asks_again_through_graphql() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/users?username=grace",
            json(200, r#"[{"id":12,"username":"grace"}]"#),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/graphql",
            json(
                200,
                r#"{"data":{"mergeRequestReviewerRereview":{"errors":[]}}}"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/users?username=grace",
            json(200, r#"[{"id":12,"username":"grace"}]"#),
        ),
        (
            Method::Post,
            "https://gitlab.com/api/graphql",
            json(
                200,
                r#"{"data":{"mergeRequestReviewerRereview":{"errors":["Reviewer not found"]}}}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_rerequest_reviews());
    block_on(gitlab.rerequest_review("t", "team/engine", 7, &"grace".into())).unwrap();
    let sent = body(&client, 1);
    assert_eq!(
        sent["variables"],
        value!({"project": "team/engine", "iid": "7", "user": "gid://gitlab/User/12"})
    );
    assert!(sent["query"].as_str().unwrap().contains(
        "mergeRequestReviewerRereview(input: {projectPath: $project, iid: $iid, userId: $user})"
    ));
    assert_eq!(
        block_on(gitlab.rerequest_review("t", "team/engine", 7, &"grace".into())),
        Err(Error::Rejected("Reviewer not found".into()))
    );
    assert!(client.finished());
}

const BITBUCKET: &str =
    "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12";

const BITBUCKET_PULL: &str = r#"{"id":12,"title":"Faster sync","description":"Skips unchanged refs.","state":"OPEN","draft":false,
  "close_source_branch":true,"source":{"branch":{"name":"sync"}},"destination":{"branch":{"name":"main"}},
  "reviewers":[{"display_name":"Grace Hopper","nickname":"grace","uuid":"{g-2}"},
               {"display_name":"Linus","nickname":"linus","uuid":"{l-3}"},
               {"display_name":"Margaret","nickname":"margaret","uuid":"{m-4}"},
               {"display_name":"Ken","nickname":"ken","uuid":"{k-5}"}],
  "participants":[{"user":{"uuid":"{g-2}"},"role":"REVIEWER","approved":true,"state":"approved","participated_on":"2026-11-12T09:00:00Z"},
                  {"user":{"uuid":"{l-3}"},"role":"REVIEWER","approved":false,"state":"changes_requested","participated_on":"2026-11-12T09:00:00Z"},
                  {"user":{"uuid":"{m-4}"},"role":"REVIEWER","approved":false,"state":null,"participated_on":"2026-11-12T09:00:00Z"},
                  {"user":{"display_name":"Ada Lovelace","nickname":"ada","uuid":"{a-1}"},"role":"PARTICIPANT","approved":true,"state":"approved","participated_on":"2026-11-12T10:00:00Z"},
                  {"user":{"display_name":"Dennis","nickname":"dennis","uuid":"{d-6}"},"role":"PARTICIPANT","approved":false,"state":null,"participated_on":"2026-11-12T10:00:00Z"}],
  "created_on":"2026-11-10T09:00:00Z","updated_on":"2026-11-12T09:00:00Z","links":{"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/12"}}}"#;

#[test]
fn bitbucket_reads_reviewer_states_and_removes_one() {
    let client = Recorded::new(vec![
        (Method::Get, BITBUCKET, json(200, BITBUCKET_PULL)),
        (Method::Get, BITBUCKET, json(200, BITBUCKET_PULL)),
        (Method::Get, BITBUCKET, json(200, BITBUCKET_PULL)),
        (Method::Put, BITBUCKET, json(200, BITBUCKET_PULL)),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_remove_reviewers());
    assert!(!bitbucket.can_rerequest_reviews() && !bitbucket.can_dismiss_reviews());
    let found = block_on(bitbucket.reviewer_states("t", "analytical/engine", 12))
        .unwrap()
        .unwrap();
    assert_eq!(
        states(&found),
        [
            ("grace", false, ReviewState::Approved, None),
            ("linus", false, ReviewState::ChangesRequested, None),
            ("margaret", false, ReviewState::Commented, None),
            ("ken", false, ReviewState::Requested, None),
            // Ada approved without having been asked; Dennis, who only
            // commented, stays in the conversation.
            ("ada", false, ReviewState::Approved, None),
        ]
    );
    block_on(bitbucket.remove_reviewer("t", "analytical/engine", 12, &"ken".into())).unwrap();
    // Everything else the pull request had goes back as it was.
    assert_eq!(
        body(&client, 3),
        value!({
            "title": "Faster sync",
            "description": "Skips unchanged refs.",
            "draft": false,
            "close_source_branch": true,
            "destination": {"branch": {"name": "main"}},
            "reviewers": [{"uuid": "{g-2}"}, {"uuid": "{l-3}"}, {"uuid": "{m-4}"}],
        })
    );
    assert!(client.finished());
}

const AZURE: &str =
    "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22";

#[test]
fn azure_reads_votes_and_groups_and_removes_by_id() {
    let pull = format!("{AZURE}?api-version=7.1");
    let body_text = r#"{"pullRequestId":22,"title":"Sync","status":"active","sourceRefName":"refs/heads/sync","targetRefName":"refs/heads/main",
      "creationDate":"2026-11-01T16:28:08Z","createdBy":{"displayName":"Ada","uniqueName":"ada@fabrikam.com"},
      "reviewers":[{"id":"aa","vote":10,"displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},
                   {"id":"bb","vote":-10,"displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"},
                   {"id":"cc","vote":0,"displayName":"[Fiber Cloud]\\Fiber Cloud Team","uniqueName":"vstfs:///Classification/TeamProject/a7573007\\Fiber Cloud Team","isContainer":true},
                   {"id":"dd","vote":0,"hasDeclined":true,"displayName":"Christie Church","uniqueName":"church@fabrikam.com"}]}"#;
    let delete = format!("{AZURE}/reviewers/cc?api-version=7.1");
    let client = Recorded::new(vec![
        (Method::Get, &pull, json(200, body_text)),
        (Method::Get, &pull, json(200, body_text)),
        (Method::Delete, &delete, json(200, "")),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    assert!(azure.can_remove_reviewers());
    assert!(!azure.can_rerequest_reviews() && !azure.can_dismiss_reviews());
    let full = "fabrikam/Fiber Cloud/app";
    let group = Reviewer::Team {
        slug: "vstfs:///Classification/TeamProject/a7573007\\Fiber Cloud Team".into(),
        name: "[Fiber Cloud]\\Fiber Cloud Team".into(),
    };
    let found = block_on(azure.reviewer_states("pat", full, 22))
        .unwrap()
        .unwrap();
    assert_eq!(
        found.iter().map(|s| s.state).collect::<Vec<_>>(),
        [
            ReviewState::Approved,
            ReviewState::ChangesRequested,
            ReviewState::Requested,
            ReviewState::Declined,
        ]
    );
    assert_eq!(found[0].name(), "Normal Paulk");
    assert_eq!(found[2].reviewer, group);
    assert_eq!(found[2].name(), "[Fiber Cloud]\\Fiber Cloud Team");
    block_on(azure.remove_reviewer("pat", full, 22, &group)).unwrap();
    assert!(client.finished());
}
