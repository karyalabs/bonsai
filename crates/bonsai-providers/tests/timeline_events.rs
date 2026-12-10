//! What happened to a pull request or issue besides comments, against
//! responses shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, EventKind, GitHub, GitLab, Gitea, ItemKind, Method, Provider,
    TimelineEvent,
};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn lines(events: &[TimelineEvent]) -> Vec<String> {
    events
        .iter()
        .map(|e| format!("{} {}", e.actor, e.describe()))
        .collect()
}

#[test]
fn github_reads_issue_events() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.github.com/repos/ada/engine/issues/42/events?per_page=100",
        json(
            200,
            r#"[
  {"event":"labeled","actor":{"login":"ada"},"created_at":"2026-12-01T09:00:00Z","label":{"name":"bug","color":"d73a4a"}},
  {"event":"assigned","actor":{"login":"ada"},"created_at":"2026-12-01T09:01:00Z","assignee":{"login":"ada"}},
  {"event":"review_requested","actor":{"login":"ada"},"created_at":"2026-12-01T09:02:00Z","requested_reviewer":{"login":"grace"}},
  {"event":"renamed","actor":{"login":"grace"},"created_at":"2026-12-01T09:03:00Z","rename":{"from":"Fix","to":"Fix the spacing"}},
  {"event":"subscribed","actor":{"login":"grace"},"created_at":"2026-12-01T09:04:00Z"},
  {"event":"head_ref_force_pushed","actor":{"login":"ada"},"created_at":"2026-12-01T09:05:00Z"},
  {"event":"merged","actor":null,"created_at":"2026-12-01T09:06:00Z","commit_id":"abc"}
]"#,
        ),
    )]);
    let events =
        block_on(GitHub::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 42))
            .unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "ada added the bug label",
            "ada self-assigned this",
            "ada requested a review from grace",
            "grace changed the title from \u{201c}Fix\u{201d} to \u{201c}Fix the spacing\u{201d}",
            "ada force-pushed the branch",
            " merged this",
        ]
    );
    assert_eq!(events[0].created_at, "2026-12-01T09:00:00Z");
}

#[test]
fn gitea_reads_the_timeline_without_comments() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://codeberg.org/api/v1/repos/ada/engine/issues/7/timeline?limit=50",
        json(
            200,
            r#"[
  {"type":"comment","user":{"login":"ada"},"created_at":"2026-12-01T09:00:00Z","body":"Hi"},
  {"type":"label","user":{"login":"ada"},"created_at":"2026-12-01T09:01:00Z","body":"1","label":{"name":"bug"}},
  {"type":"label","user":{"login":"ada"},"created_at":"2026-12-01T09:02:00Z","body":"","label":{"name":"wontfix"}},
  {"type":"assignees","user":{"login":"ada"},"created_at":"2026-12-01T09:03:00Z","assignee":{"login":"grace"},"removed_assignee":true},
  {"type":"milestone","user":{"login":"ada"},"created_at":"2026-12-01T09:04:00Z","milestone":{"title":"1.0"}},
  {"type":"change_title","user":{"login":"ada"},"created_at":"2026-12-01T09:05:00Z","old_title":"a","new_title":"b"},
  {"type":"close","user":{"login":"grace"},"created_at":"2026-12-01T09:06:00Z"}
]"#,
        ),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let events = block_on(gitea.events("t", "ada/engine", ItemKind::Issue, 7)).unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "ada added the bug label",
            "ada removed the wontfix label",
            "ada unassigned grace",
            "ada added this to the 1.0 milestone",
            "ada changed the title from \u{201c}a\u{201d} to \u{201c}b\u{201d}",
            "grace closed this",
        ]
    );
}

#[test]
fn gitlab_merges_label_milestone_and_state_events_by_time() {
    let base = "https://gitlab.com/api/v4/projects/ada%2Fengine/merge_requests/9";
    let client = Recorded::new(vec![
        (
            Method::Get,
            &format!("{base}/resource_label_events?per_page=100"),
            json(
                200,
                r#"[{"action":"add","user":{"username":"ada"},"created_at":"2026-12-01T09:00:00.000Z","label":{"name":"bug"}},
                    {"action":"remove","user":{"username":"ada"},"created_at":"2026-12-01T09:05:00.000Z","label":{"name":"bug"}}]"#,
            ),
        ),
        (
            Method::Get,
            &format!("{base}/resource_milestone_events?per_page=100"),
            json(
                200,
                r#"[{"action":"add","user":{"username":"grace"},"created_at":"2026-12-01T09:02:00.000Z","milestone":{"title":"1.0"}}]"#,
            ),
        ),
        (
            Method::Get,
            &format!("{base}/resource_state_events?per_page=100"),
            json(
                200,
                r#"[{"state":"merged","user":{"username":"grace"},"created_at":"2026-12-01T09:09:00.000Z"}]"#,
            ),
        ),
    ]);
    let events =
        block_on(GitLab::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 9)).unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "ada added the bug label",
            "grace added this to the 1.0 milestone",
            "ada removed the bug label",
            "grace merged this",
        ]
    );
    assert_eq!(events[3].kind, EventKind::Merged);
}

/// A Bitbucket user as the activity log gives them.
fn bb_user(name: &str, nickname: &str) -> String {
    format!(
        r#"{{"display_name":"{name}","uuid":"{{6a1f}}","links":{{"self":{{"href":"https://api.bitbucket.org/2.0/users/%7B6a1f%7D"}},"html":{{"href":"https://bitbucket.org/%7B6a1f%7D/"}},"avatar":{{"href":"https://avatar-management--avatars.us-west-2.prod.public.atl-paas.net/x/128"}}}},"type":"user","nickname":"{nickname}","account_id":"557058:1"}}"#
    )
}

/// One `update` entry of the activity log: the pull request as it was
/// after a change.
fn bb_update(state: &str, title: &str, hash: &str, who: &str, date: &str) -> String {
    format!(
        r#"{{"update":{{"description":"","title":"{title}","destination":{{"commit":{{"type":"commit","hash":"6a2c16e4a152"}},"branch":{{"name":"main"}},"repository":{{"name":"engine","type":"repository","full_name":"ada/engine","uuid":"{{1}}"}}}},"reason":"","source":{{"commit":{{"type":"commit","hash":"{hash}"}},"branch":{{"name":"spacing"}},"repository":{{"name":"engine","type":"repository","full_name":"ada/engine","uuid":"{{1}}"}}}},"state":"{state}","author":{who},"date":"{date}"}},"pull_request":{{"type":"pullrequest","id":5,"title":"{title}"}}}}"#
    )
}

fn bb_vote(key: &str, who: &str, date: &str) -> String {
    format!(
        r#"{{"{key}":{{"date":"{date}","pullrequest":{{"type":"pullrequest","id":5,"title":"Fix the spacing"}},"user":{who}}},"pull_request":{{"type":"pullrequest","id":5,"title":"Fix the spacing"}}}}"#
    )
}

#[test]
fn bitbucket_reads_the_activity_log() {
    let ada = bb_user("Ada Lovelace", "ada");
    let grace = bb_user("Grace Hopper", "grace");
    let first =
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/5/activity?pagelen=50";
    let second = "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/5/activity?pagelen=50&ctx=abc";
    // Newest first, as Bitbucket lists it, over two pages.
    let page_one = format!(
        r#"{{"pagelen":50,"next":"{second}","values":[{},{},{},{}]}}"#,
        bb_update(
            "MERGED",
            "Fix the spacing",
            "728c8bad1813",
            &grace,
            "2026-12-01T09:09:00.000000+00:00"
        ),
        bb_vote("approval", &grace, "2026-12-01T09:08:00.000000+00:00"),
        bb_update(
            "OPEN",
            "Fix the spacing",
            "728c8bad1813",
            &ada,
            "2026-12-01T09:07:00.000000+00:00"
        ),
        r#"{"comment":{"id":118571088,"deleted":false,"content":{"raw":"Looks good","markup":"markdown","html":"<p>Looks good</p>","type":"rendered"},"created_on":"2026-12-01T09:06:00.000000+00:00","updated_on":"2026-12-01T09:06:00.000000+00:00","type":"pullrequest_comment"},"pull_request":{"type":"pullrequest","id":5,"title":"Fix"}}"#,
    );
    let page_two = format!(
        r#"{{"pagelen":50,"values":[{},{},{}]}}"#,
        bb_vote(
            "changes_requested",
            &grace,
            "2026-12-01T09:05:00.000000+00:00"
        ),
        // A push: the same title and state with a new source commit.
        bb_update(
            "OPEN",
            "Fix",
            "aaaaaaaaaaaa",
            &ada,
            "2026-12-01T09:03:00.000000+00:00"
        ),
        // How it was opened.
        bb_update(
            "OPEN",
            "Fix",
            "000000000000",
            &ada,
            "2026-12-01T09:00:00.000000+00:00"
        ),
    );
    let client = Recorded::new(vec![
        (Method::Get, first, json(200, &page_one)),
        (Method::Get, second, json(200, &page_two)),
    ]);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 5))
            .unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "Grace Hopper requested changes",
            "Ada Lovelace changed the title from \u{201c}Fix\u{201d} to \u{201c}Fix the spacing\u{201d}",
            "Grace Hopper approved this",
            "Grace Hopper merged this",
        ]
    );
    assert_eq!(events[3].kind, EventKind::Merged);
    assert_eq!(events[3].created_at, "2026-12-01T09:09:00.000000+00:00");
    assert!(client.finished());
}

#[test]
fn bitbucket_reads_a_declined_pull_request() {
    let ada = bb_user("Ada Lovelace", "ada");
    let body = format!(
        r#"{{"pagelen":50,"values":[{},{}]}}"#,
        bb_update(
            "DECLINED",
            "Fix",
            "000000000000",
            &ada,
            "2026-12-01T10:00:00.000000+00:00"
        ),
        bb_update(
            "OPEN",
            "Fix",
            "000000000000",
            &ada,
            "2026-12-01T09:00:00.000000+00:00"
        ),
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/5/activity?pagelen=50",
        json(200, &body),
    )]);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 5))
            .unwrap();
    assert_eq!(lines(&events), vec!["Ada Lovelace closed this"]);
}

/// A whole log starts from an open pull request, so a first entry that
/// merges it is still shown.
#[test]
fn bitbucket_shows_a_merge_that_is_the_whole_log() {
    let ada = bb_user("Ada Lovelace", "ada");
    let body = format!(
        r#"{{"pagelen":50,"values":[{}]}}"#,
        bb_update(
            "MERGED",
            "Fix",
            "000000000000",
            &ada,
            "2026-12-01T10:00:00.000000+00:00"
        ),
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/5/activity?pagelen=50",
        json(200, &body),
    )]);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 5))
            .unwrap();
    assert_eq!(lines(&events), vec!["Ada Lovelace merged this"]);
}

/// Changes Bitbucket dates the same keep the order they were listed in.
#[test]
fn bitbucket_keeps_the_order_of_updates_at_the_same_time() {
    let ada = bb_user("Ada Lovelace", "ada");
    let at = "2026-12-01T10:00:00.000000+00:00";
    // Newest first: opened, renamed, then merged, all at once.
    let body = format!(
        r#"{{"pagelen":50,"values":[{},{},{}]}}"#,
        bb_update("MERGED", "Fix the spacing", "000000000000", &ada, at),
        bb_update("OPEN", "Fix the spacing", "000000000000", &ada, at),
        bb_update("OPEN", "Fix", "000000000000", &ada, at),
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/5/activity?pagelen=50",
        json(200, &body),
    )]);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 5))
            .unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "Ada Lovelace changed the title from \u{201c}Fix\u{201d} to \u{201c}Fix the spacing\u{201d}",
            "Ada Lovelace merged this",
        ]
    );
}

/// A long log is read only so far, and what the oldest page read shows is
/// where the pull request stood, not something that happened.
#[test]
fn bitbucket_stops_after_a_few_pages_of_activity() {
    let ada = bb_user("Ada Lovelace", "ada");
    let base =
        "https://api.bitbucket.org/2.0/repositories/ada/engine/pullrequests/5/activity?pagelen=50";
    let urls: Vec<String> = (0..4)
        .map(|i| {
            if i == 0 {
                base.to_owned()
            } else {
                format!("{base}&ctx={i}")
            }
        })
        .collect();
    let script: Vec<(Method, &str, _)> = (0..4)
        .map(|i| {
            let state = if i == 0 { "MERGED" } else { "OPEN" };
            // The oldest read is declined and named otherwise: where the
            // pull request stood, not a change to show.
            let (state, title) = if i == 3 {
                ("DECLINED", "Old")
            } else {
                (state, "Fix")
            };
            let body = format!(
                r#"{{"pagelen":50,"next":"{base}&ctx={}","values":[{}]}}"#,
                i + 1,
                bb_update(
                    state,
                    title,
                    "000000000000",
                    &ada,
                    &format!("2026-12-01T09:0{}:00.000000+00:00", 9 - i)
                )
            );
            (Method::Get, urls[i].as_str(), json(200, &body))
        })
        .collect();
    let client = Recorded::new(script);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::PullRequest, 5))
            .unwrap();
    // From the declined and renamed oldest entry, the reopening and the
    // rename of the next one are shown; nothing for that entry itself.
    assert_eq!(
        lines(&events),
        vec![
            "Ada Lovelace changed the title from \u{201c}Old\u{201d} to \u{201c}Fix\u{201d}",
            "Ada Lovelace reopened this",
            "Ada Lovelace merged this",
        ]
    );
    assert!(
        events
            .iter()
            .all(|e| e.created_at != "2026-12-01T09:06:00.000000+00:00")
    );
    assert!(client.finished());
}

#[test]
fn bitbucket_has_no_issue_events() {
    let client = Recorded::new(vec![]);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::Issue, 1)).unwrap();
    assert_eq!(events, Vec::<TimelineEvent>::new());
}

/// An Azure DevOps system thread: its kind and details are properties, and
/// who they name are numbers into `identities`.
fn az_thread(id: u64, at: &str, text: &str, properties: &str, identities: &str) -> String {
    format!(
        r#"{{"id":{id},"publishedDate":"{at}","lastUpdatedDate":"{at}","comments":[{{"id":1,"parentCommentId":0,"author":{{"id":"19d9411e","displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"}},"content":"{text}","publishedDate":"{at}","lastUpdatedDate":"{at}","commentType":"system"}}],"threadContext":null,"properties":{properties},"identities":{identities},"isDeleted":false}}"#
    )
}

fn az_string(value: &str) -> String {
    format!(r#"{{"$type":"System.String","$value":"{value}"}}"#)
}

#[test]
fn azure_devops_reads_votes_and_status_changes_from_system_threads() {
    let johnnie = r#"{"1":{"id":"19d9411e","displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"}}"#;
    let both = r#"{"1":{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},"2":{"id":"19d9411e","displayName":"Johnnie McLeod","uniqueName":"mcleod@fabrikam.com"}}"#;
    let vote = |value: &str| {
        format!(
            r#"{{"CodeReviewThreadType":{},"CodeReviewVoteResult":{},"CodeReviewVotedByInitiatorIdentity":{},"CodeReviewVotedByIdentity":{}}}"#,
            az_string("VoteUpdate"),
            az_string(value),
            az_string("1"),
            az_string("1")
        )
    };
    let status = |value: &str| {
        format!(
            r#"{{"CodeReviewThreadType":{},"CodeReviewStatus":{},"CodeReviewStatusUpdatedByIdentity":{}}}"#,
            az_string("StatusUpdate"),
            az_string(value),
            az_string("1")
        )
    };
    let threads = [
        // Newest first here: what is read is put in order.
        az_thread(
            160,
            "2026-11-01T17:10:00.5Z",
            "Johnnie McLeod updated the pull request status to Completed",
            &status("Completed"),
            johnnie,
        ),
        az_thread(
            159,
            "2026-11-01T17:05:00.5Z",
            "Johnnie McLeod updated the pull request status to Active",
            &status("Active"),
            johnnie,
        ),
        az_thread(
            158,
            "2026-11-01T17:00:00.5Z",
            "Johnnie McLeod updated the pull request status to Abandoned",
            &status("Abandoned"),
            johnnie,
        ),
        az_thread(155, "2026-11-01T16:50:00.5Z", "Johnnie McLeod voted 10", &vote("10"), johnnie),
        az_thread(154, "2026-11-01T16:45:00.5Z", "Johnnie McLeod voted 0", &vote("0"), johnnie),
        az_thread(153, "2026-11-01T16:40:00.5Z", "Johnnie McLeod voted -5", &vote("-5"), johnnie),
        az_thread(
            152,
            "2026-11-01T16:35:00.5Z",
            "Normal Paulk added Johnnie McLeod as a reviewer",
            &format!(
                r#"{{"CodeReviewThreadType":{},"CodeReviewReviewersUpdatedNumAdded":{{"$type":"System.Int32","$value":1}},"CodeReviewReviewersUpdatedNumChanged":{{"$type":"System.Int32","$value":0}},"CodeReviewReviewersUpdatedNumDeclined":{{"$type":"System.Int32","$value":0}},"CodeReviewReviewersUpdatedNumRemoved":{{"$type":"System.Int32","$value":0}},"CodeReviewReviewersUpdatedAddedIdentity":{},"CodeReviewReviewersUpdatedByIdentity":{}}}"#,
                az_string("ReviewersUpdate"),
                az_string("2"),
                az_string("1")
            ),
            both,
        ),
        // A push, which is not shown.
        az_thread(
            151,
            "2026-11-01T16:32:00.5Z",
            "Normal Paulk pushed 1 commit",
            &format!(
                r#"{{"CodeReviewThreadType":{},"CodeReviewRefNewCommitsCount":{{"$type":"System.Int32","$value":1}}}}"#,
                az_string("RefUpdate")
            ),
            "{}",
        ),
        // A comment someone wrote, and the service's own note.
        r#"{"id":147,"publishedDate":"2026-11-01T16:30:48.91Z","comments":[{"id":1,"parentCommentId":0,"author":{"id":"d6245f20","displayName":"Normal Paulk","uniqueName":"paulk@fabrikam.com"},"content":"This new feature looks good!","publishedDate":"2026-11-01T16:30:48.91Z","commentType":"text","usersLiked":[]}],"status":"active","threadContext":null,"isDeleted":false}"#.to_owned(),
        r#"{"id":146,"publishedDate":"2026-11-01T16:30:41.123Z","comments":[{"id":1,"parentCommentId":0,"author":{"id":"41113706","displayName":"[DefaultCollection]\\Project Collection Service Accounts","isContainer":true},"content":"The pull request is mergable.","publishedDate":"2026-11-01T16:30:41.123Z","commentType":"system"}],"threadContext":null,"properties":{},"isDeleted":false}"#.to_owned(),
    ];
    let body = format!(
        r#"{{"value":[{}],"count":{}}}"#,
        threads.join(","),
        threads.len()
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22/threads?api-version=7.1",
        json(200, &body),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let events =
        block_on(azure.events("pat", "fabrikam/Fiber Cloud/app", ItemKind::PullRequest, 22))
            .unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "Normal Paulk requested a review from Johnnie McLeod",
            "Johnnie McLeod requested changes",
            "Johnnie McLeod approved this",
            "Johnnie McLeod closed this",
            "Johnnie McLeod reopened this",
            "Johnnie McLeod merged this",
        ]
    );
    assert_eq!(events[5].kind, EventKind::Merged);
    assert_eq!(events[5].created_at, "2026-11-01T17:10:00.5Z");
    assert!(client.finished());
}

/// A thread without the identities it names falls back on who the system
/// comment is by.
#[test]
fn azure_devops_names_the_comments_author_without_identities() {
    let properties = format!(
        r#"{{"CodeReviewThreadType":{},"CodeReviewVoteResult":{}}}"#,
        az_string("VoteUpdate"),
        az_string("5")
    );
    let body = format!(
        r#"{{"value":[{}],"count":1}}"#,
        az_thread(
            155,
            "2026-11-01T16:50:00.5Z",
            "Johnnie McLeod voted 5",
            &properties,
            "null"
        )
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22/threads?api-version=7.1",
        json(200, &body),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let events =
        block_on(azure.events("pat", "fabrikam/Fiber Cloud/app", ItemKind::PullRequest, 22))
            .unwrap();
    assert_eq!(lines(&events), vec!["Johnnie McLeod approved this"]);
}

/// Azure DevOps Server, and Microsoft's own sample, name people by display
/// name rather than by identity.
#[test]
fn azure_devops_reads_the_older_display_name_properties() {
    let threads = [
        az_thread(
            156,
            "2026-11-01T16:50:00.5Z",
            "Normal Paulk voted 10",
            &format!(
                r#"{{"CodeReviewThreadType":{},"CodeReviewVoteResult":{},"CodeReviewVotedByDisplayName":{}}}"#,
                az_string("VoteUpdate"),
                az_string("10"),
                az_string("Normal Paulk")
            ),
            "null",
        ),
        // As in Microsoft's sample: `Displayname`, with a lower-case n.
        az_thread(
            152,
            "2026-11-01T16:35:00.5Z",
            "Normal Paulk added Johnnie McLeod as a reviewer",
            &format!(
                r#"{{"CodeReviewThreadType":{},"CodeReviewReviewersUpdatedNumAdded":{{"$type":"System.Int32","$value":1}},"CodeReviewReviewersUpdatedNumChanged":{{"$type":"System.Int32","$value":0}},"CodeReviewReviewersUpdatedNumDeclined":{{"$type":"System.Int32","$value":0}},"CodeReviewReviewersUpdatedNumRemoved":{{"$type":"System.Int32","$value":0}},"CodeReviewReviewersUpdatedAddedDisplayName":{},"CodeReviewReviewersUpdatedByDisplayname":{}}}"#,
                az_string("ReviewersUpdate"),
                az_string("Johnnie McLeod"),
                az_string("Normal Paulk")
            ),
            "null",
        ),
        // And with a capital N.
        az_thread(
            151,
            "2026-11-01T16:30:00.5Z",
            "Grace Hopper added Ada Lovelace as a reviewer",
            &format!(
                r#"{{"CodeReviewThreadType":{},"CodeReviewReviewersUpdatedNumAdded":{{"$type":"System.Int32","$value":1}},"CodeReviewReviewersUpdatedAddedDisplayName":{},"CodeReviewReviewersUpdatedByDisplayName":{}}}"#,
                az_string("ReviewersUpdate"),
                az_string("Ada Lovelace"),
                az_string("Grace Hopper")
            ),
            "null",
        ),
        // A status change without its identity keeps to the note's author.
        az_thread(
            160,
            "2026-11-01T17:10:00.5Z",
            "Johnnie McLeod updated the pull request status to Completed",
            &format!(
                r#"{{"CodeReviewThreadType":{},"CodeReviewStatus":{}}}"#,
                az_string("StatusUpdate"),
                az_string("Completed")
            ),
            "null",
        ),
    ];
    let body = format!(
        r#"{{"value":[{}],"count":{}}}"#,
        threads.join(","),
        threads.len()
    );
    let client = Recorded::new(vec![(
        Method::Get,
        "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/22/threads?api-version=7.1",
        json(200, &body),
    )]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let events =
        block_on(azure.events("pat", "fabrikam/Fiber Cloud/app", ItemKind::PullRequest, 22))
            .unwrap();
    assert_eq!(
        lines(&events),
        vec![
            "Grace Hopper requested a review from Ada Lovelace",
            "Normal Paulk requested a review from Johnnie McLeod",
            "Normal Paulk approved this",
            "Johnnie McLeod merged this",
        ]
    );
}

#[test]
fn azure_devops_has_no_work_item_events() {
    let client = Recorded::new(vec![]);
    let azure = AzureDevOps::new(&client, "dev.azure.com");
    let events =
        block_on(azure.events("pat", "fabrikam/Fiber Cloud/app", ItemKind::Issue, 1)).unwrap();
    assert_eq!(events, Vec::<TimelineEvent>::new());
}
