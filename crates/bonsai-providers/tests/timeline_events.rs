//! What happened to a pull request or issue besides comments, against
//! responses shaped like the documented ones.

mod recorded;

use bonsai_providers::{
    Bitbucket, EventKind, GitHub, GitLab, Gitea, ItemKind, Method, Provider, TimelineEvent,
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

#[test]
fn bitbucket_reports_no_events() {
    let client = Recorded::new(vec![]);
    let events =
        block_on(Bitbucket::new(&client).events("t", "ada/engine", ItemKind::Issue, 1)).unwrap();
    assert_eq!(events, Vec::<TimelineEvent>::new());
}
