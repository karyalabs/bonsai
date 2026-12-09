//! The Inbox Bitbucket and Azure DevOps have no API for, made from pull
//! requests: review requests the account hasn't acted on, and its own
//! pull requests with someone else's comment, vote or a failed build.

mod recorded;

use bonsai_providers::{AzureDevOps, Bitbucket, Method, Notification, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json};

fn summary(list: &[Notification]) -> Vec<(&str, Option<u64>, &str, &str)> {
    list.iter()
        .map(|n| {
            (
                n.id.as_str(),
                n.number,
                n.reason.as_str(),
                n.updated_at.as_str(),
            )
        })
        .collect()
}

const ADA: &str = r#"{"type":"user","display_name":"Ada Lovelace","nickname":"ada","uuid":"{a-1}","account_id":"5f"}"#;
const GRACE: &str = r#"{"type":"user","display_name":"Grace Hopper","nickname":"grace","uuid":"{g-2}","account_id":"6a"}"#;

/// Someone's part in a pull request: who, their role, whether they
/// approved, their state and when they last took part.
type Part<'a> = (&'a str, &'a str, bool, Option<&'a str>, Option<&'a str>);

fn bitbucket_pull(id: u64, author: &str, reviewers: &[&str], participants: &[Part]) -> String {
    let participants: Vec<String> = participants
        .iter()
        .map(|(user, role, approved, state, on)| {
            let state = state.map_or("null".to_owned(), |s| format!("\"{s}\""));
            let on = on.map_or("null".to_owned(), |s| format!("\"{s}\""));
            format!(
                r#"{{"type":"participant","user":{user},"role":"{role}","approved":{approved},"state":{state},"participated_on":{on}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"type":"pullrequest","id":{id},"title":"Pull {id}","description":"","state":"OPEN","draft":false,
  "author":{author},
  "source":{{"branch":{{"name":"topic-{id}"}},"commit":{{"hash":"abc{id}"}},"repository":{{"full_name":"analytical/engine"}}}},
  "destination":{{"branch":{{"name":"main"}},"commit":{{"hash":"def"}},"repository":{{"full_name":"analytical/engine"}}}},
  "reviewers":[{}],"participants":[{}],
  "comment_count":1,"created_on":"2026-12-01T09:00:00.000000+00:00","updated_on":"2026-12-0{id_day}T09:00:00.000000+00:00",
  "links":{{"html":{{"href":"https://bitbucket.org/analytical/engine/pull-requests/{id}"}}}}}}"#,
        reviewers.join(","),
        participants.join(","),
        id_day = id % 9 + 1,
    )
}

const FIELDS: &str = "fields=%2Bvalues.participants,%2Bvalues.reviewers";

#[test]
fn bitbucket_makes_an_inbox_from_pull_requests() {
    // Ada's own 12: Grace asked for changes. Her own 13: nobody did
    // anything, but its build failed. Grace's 7 asks Ada for a review;
    // Grace's 8 too, but Ada approved it.
    let own = format!(
        r#"{{"values":[{},{}]}}"#,
        bitbucket_pull(
            12,
            ADA,
            &[GRACE],
            &[
                (
                    GRACE,
                    "REVIEWER",
                    false,
                    Some("changes_requested"),
                    Some("2026-12-05T10:00:00.000000+00:00")
                ),
                (
                    ADA,
                    "PARTICIPANT",
                    false,
                    None,
                    Some("2026-12-07T10:00:00.000000+00:00")
                ),
            ]
        ),
        bitbucket_pull(13, ADA, &[], &[]),
    );
    let asked = format!(
        r#"{{"values":[{},{}]}}"#,
        bitbucket_pull(7, GRACE, &[ADA], &[(ADA, "REVIEWER", false, None, None)]),
        bitbucket_pull(
            8,
            GRACE,
            &[ADA],
            &[(
                ADA,
                "REVIEWER",
                true,
                Some("approved"),
                Some("2026-12-02T09:00:00.000000+00:00")
            )]
        ),
    );
    let user = "https://api.bitbucket.org/2.0/user";
    let client = Recorded::new(vec![
        (
            Method::Get,
            user,
            json(
                200,
                r#"{"type":"user","username":"ada","display_name":"Ada Lovelace","uuid":"{a-1}"}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user/workspaces?pagelen=100",
            json(
                200,
                r#"{"values":[{"type":"workspace_access","workspace":{"type":"workspace_base","slug":"analytical","uuid":"{w-1}"}}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!(
                "https://api.bitbucket.org/2.0/workspaces/analytical/pullrequests/%7Ba-1%7D?state=OPEN&sort=-updated_on&pagelen=20&{FIELDS}"
            ),
            json(200, &own),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical?role=member&sort=-updated_on&pagelen=10&fields=values.full_name,values.updated_on",
            json(
                200,
                r#"{"values":[{"full_name":"analytical/engine","updated_on":"2026-12-08T09:00:00.000000+00:00"}]}"#,
            ),
        ),
        (
            Method::Get,
            &format!(
                "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests?state=OPEN&pagelen=20&sort=-updated_on&q=state%3D%22OPEN%22%20AND%20reviewers.uuid%3D%22%7Ba-1%7D%22&{FIELDS}"
            ),
            json(200, &asked),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/13/statuses?pagelen=20&sort=-updated_on",
            json(
                200,
                r#"{"values":[{"type":"build","key":"ci","name":"CI","state":"FAILED","updated_on":"2026-12-06T11:00:00.000000+00:00"},
                              {"type":"build","key":"lint","state":"SUCCESSFUL","updated_on":"2026-12-06T12:00:00.000000+00:00"}]}"#,
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/statuses?pagelen=20&sort=-updated_on",
            json(200, r#"{"values":[]}"#),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_list_all_notifications() && !bitbucket.keeps_read_state());
    let poll = block_on(bitbucket.all_notifications("t", None)).unwrap();
    assert_eq!(poll.poll_interval, Some(300));
    let list = poll.notifications.unwrap();
    assert_eq!(
        summary(&list),
        [
            (
                "analytical/engine#13",
                Some(13),
                "CI failed",
                "2026-12-06T11:00:00Z"
            ),
            (
                "analytical/engine#12",
                Some(12),
                "Changes requested",
                "2026-12-05T10:00:00Z"
            ),
            (
                "analytical/engine#7",
                Some(7),
                "Review requested",
                "2026-12-01T09:00:00Z"
            ),
        ]
    );
    assert_eq!(list[2].repository.as_deref(), Some("analytical/engine"));
    assert_eq!(
        list[2].repository_url.as_deref(),
        Some("https://bitbucket.org/analytical/engine")
    );
    assert_eq!(
        list[2].web_url.as_deref(),
        Some("https://bitbucket.org/analytical/engine/pull-requests/7")
    );
    assert!(list[2].wants_attention());
    // The host keeps no read state: marking asks nothing of it.
    block_on(bitbucket.mark_notification_read("t", "analytical/engine#7")).unwrap();
    assert!(client.finished());
}

#[test]
fn bitbucket_reads_one_repositorys_inbox_in_one_list() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, r#"{"username":"ada","uuid":"{a-1}"}"#),
        ),
        (
            Method::Get,
            &format!(
                "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests?state=OPEN&pagelen=50&sort=-updated_on&q=state%3D%22OPEN%22%20AND%20%28reviewers.uuid%3D%22%7Ba-1%7D%22%20OR%20author.uuid%3D%22%7Ba-1%7D%22%29&{FIELDS}"
            ),
            json(
                200,
                &format!(
                    r#"{{"values":[{}]}}"#,
                    bitbucket_pull(7, GRACE, &[ADA], &[])
                ),
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let list = block_on(bitbucket.notifications("t", "analytical/engine")).unwrap();
    assert_eq!(
        summary(&list),
        [(
            "analytical/engine#7",
            Some(7),
            "Review requested",
            "2026-12-01T09:00:00Z"
        )]
    );
    assert!(client.finished());
}

/// A read that the host's own trouble cut short fails, rather than
/// listing less: an item that left the list would come back as if new.
/// A build list that just isn't there only leaves the builds out.
#[test]
fn bitbucket_fails_the_read_for_trouble_that_is_not_one_repositorys() {
    let read = |status: u16| {
        let client = Recorded::new(vec![
            (
                Method::Get,
                "https://api.bitbucket.org/2.0/user",
                json(200, r#"{"username":"ada","uuid":"{a-1}"}"#),
            ),
            (
                Method::Get,
                &format!(
                    "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests?state=OPEN&pagelen=50&sort=-updated_on&q=state%3D%22OPEN%22%20AND%20%28reviewers.uuid%3D%22%7Ba-1%7D%22%20OR%20author.uuid%3D%22%7Ba-1%7D%22%29&{FIELDS}"
                ),
                json(
                    200,
                    &format!(
                        r#"{{"values":[{}]}}"#,
                        bitbucket_pull(
                            12,
                            ADA,
                            &[GRACE],
                            &[(
                                GRACE,
                                "REVIEWER",
                                false,
                                None,
                                Some("2026-12-02T10:00:00.000000+00:00")
                            )]
                        )
                    ),
                ),
            ),
            (
                Method::Get,
                "https://api.bitbucket.org/2.0/repositories/analytical/engine/pullrequests/12/statuses?pagelen=20&sort=-updated_on",
                json(status, r#"{"type":"error","error":{"message":"No"}}"#),
            ),
        ]);
        let bitbucket = Bitbucket::new(&client);
        let list = block_on(bitbucket.notifications("t", "analytical/engine"));
        assert!(client.finished());
        list
    };
    assert!(read(503).is_err());
    let list = read(404).unwrap();
    assert_eq!(
        summary(&list),
        [(
            "analytical/engine#12",
            Some(12),
            "New comment",
            "2026-12-02T10:00:00Z"
        )]
    );
}

const AZURE_ME: &str = r#"{"authenticatedUser":{"id":"d6245f20-2af8-44f4-9451-8107cb2767db","providerDisplayName":"Ada Lovelace"}}"#;
const ADA_ID: &str = "d6245f20-2af8-44f4-9451-8107cb2767db";

fn azure_pull(id: u64, author: &str, created: &str, reviewers: &str) -> String {
    format!(
        r#"{{"repository":{{"id":"3411ebc1","name":"app","project":{{"id":"a7573007","name":"Fiber Cloud"}}}},"pullRequestId":{id},"status":"active","isDraft":false,"createdBy":{{"id":"{author}","displayName":"Someone","uniqueName":"someone@fabrikam.com"}},"creationDate":"{created}","title":"Pull {id}","sourceRefName":"refs/heads/topic-{id}","targetRefName":"refs/heads/main","reviewers":[{reviewers}]}}"#
    )
}

#[test]
fn azure_devops_makes_an_inbox_from_pull_requests() {
    let projects = r#"{"count":2,"value":[
        {"id":"eb6e4656","name":"Old","state":"wellFormed","lastUpdateTime":"2025-01-01T00:00:00Z"},
        {"id":"a7573007","name":"Fiber Cloud","state":"wellFormed","lastUpdateTime":"2026-11-01T00:00:00Z"}]}"#;
    let search = |project: &str, who: &str| {
        format!(
            "https://dev.azure.com/fabrikam/{project}/_apis/git/pullrequests?searchCriteria.status=active&searchCriteria.{who}={ADA_ID}&$top=50&api-version=7.1"
        )
    };
    // Ada is asked on 22 and hasn't voted; on 23 she voted already.
    let me_reviewing =
        |vote: i32| format!(r#"{{"id":"{ADA_ID}","vote":{vote},"displayName":"Ada Lovelace"}}"#);
    let asked = format!(
        r#"{{"value":[{},{}]}}"#,
        azure_pull(22, "19d9411e", "2026-12-02T08:00:00.123Z", &me_reviewing(0)),
        azure_pull(23, "19d9411e", "2026-12-02T09:00:00Z", &me_reviewing(10)),
    );
    // Ada's own 24, with Johnnie's comment and vote; and her own 25,
    // with a failed build.
    let mine = format!(
        r#"{{"value":[{},{}]}}"#,
        azure_pull(24, ADA_ID, "2026-12-03T09:00:00Z", ""),
        azure_pull(25, ADA_ID, "2026-12-01T09:00:00Z", ""),
    );
    let threads = r#"{"value":[
        {"id":1,"comments":[{"id":1,"author":{"id":"19d9411e","displayName":"Johnnie McLeod"},"content":"Why tabs?","publishedDate":"2026-12-04T10:00:00.5Z","commentType":"text"},
                            {"id":2,"author":{"id":"d6245f20-2af8-44f4-9451-8107cb2767db","displayName":"Ada Lovelace"},"content":"Because.","publishedDate":"2026-12-06T10:00:00Z","commentType":"text"}]},
        {"id":2,"properties":{"CodeReviewThreadType":{"$type":"System.String","$value":"VoteUpdate"},"CodeReviewVoteResult":{"$type":"System.String","$value":"-5"}},
         "comments":[{"id":1,"author":{"id":"19d9411e","displayName":"Johnnie McLeod"},"content":"Johnnie McLeod voted -5","publishedDate":"2026-12-05T10:00:00Z","commentType":"system"}]}]}"#;
    let threads_of = |id: u64| {
        format!(
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/git/repositories/app/pullRequests/{id}/threads?api-version=7.1"
        )
    };
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/connectionData",
            json(200, AZURE_ME),
        ),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/_apis/projects?$top=100&api-version=7.1",
            json(200, projects),
        ),
        // The most recently changed project first.
        (
            Method::Get,
            &search("Fiber%20Cloud", "reviewerId"),
            json(200, &asked),
        ),
        (
            Method::Get,
            &search("Fiber%20Cloud", "creatorId"),
            json(200, &mine),
        ),
        (
            Method::Get,
            &search("Old", "reviewerId"),
            json(200, r#"{"value":[]}"#),
        ),
        (
            Method::Get,
            &search("Old", "creatorId"),
            json(
                404,
                r#"{"message":"TF200016: The following project does not have Repos enabled."}"#,
            ),
        ),
        (Method::Get, &threads_of(24), json(200, threads)),
        (Method::Get, &threads_of(25), json(200, r#"{"value":[]}"#)),
        (
            Method::Get,
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_apis/build/builds?reasonFilter=pullRequest&resultFilter=failed&queryOrder=finishTimeDescending&minTime=2026-12-01T09%3A00%3A00Z&$top=50&api-version=7.1",
            json(
                200,
                r#"{"value":[{"id":9,"status":"completed","result":"failed","sourceBranch":"refs/pull/25/merge","finishTime":"2026-12-07T10:00:00.25Z","triggerInfo":{"pr.number":"25"}},
                             {"id":8,"status":"completed","result":"failed","sourceBranch":"refs/pull/99/merge","finishTime":"2026-12-08T10:00:00Z"}]}"#,
            ),
        ),
    ]);
    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    assert!(azure.can_list_all_notifications() && !azure.keeps_read_state());
    let poll = block_on(azure.all_notifications("pat", None)).unwrap();
    assert_eq!(poll.poll_interval, Some(300));
    let list = poll.notifications.unwrap();
    assert_eq!(
        summary(&list),
        [
            (
                "fabrikam/Fiber Cloud/app#25",
                Some(25),
                "CI failed",
                "2026-12-07T10:00:00Z"
            ),
            (
                "fabrikam/Fiber Cloud/app#24",
                Some(24),
                "Changes requested",
                "2026-12-05T10:00:00Z"
            ),
            (
                "fabrikam/Fiber Cloud/app#22",
                Some(22),
                "Review requested",
                "2026-12-02T08:00:00Z"
            ),
        ]
    );
    assert_eq!(
        list[2].web_url.as_deref(),
        Some("https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app/pullrequest/22")
    );
    assert_eq!(
        list[2].repository_url.as_deref(),
        Some("https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app")
    );
    assert!(client.finished());
}
