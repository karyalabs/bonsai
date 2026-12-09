use super::*;

const BOTH: Wants = Wants {
    failed: true,
    passed: true,
};
const DEFAULT: Wants = Wants {
    failed: true,
    passed: false,
};

fn push(sha: &str) -> Push {
    Push {
        root: PathBuf::from("/work/engine"),
        branch: "feature".into(),
        sha: sha.into(),
        at: Instant::now(),
        wall: SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000),
    }
}

fn reading(sha: &str, state: CheckState) -> Reading {
    Reading {
        sha: sha.into(),
        state,
        started_after_push: false,
    }
}

#[test]
fn tells_when_a_running_head_fails() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    assert_eq!(
        watch.observe(&push, &reading("abc", CheckState::Pending), DEFAULT),
        None
    );
    assert_eq!(
        watch.observe(&push, &reading("abc", CheckState::Failure), DEFAULT),
        Some(Outcome::Failed)
    );
}

#[test]
fn a_head_is_finished_once_its_ci_failed_or_passed() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    assert!(!watch.finished("abc"));
    watch.observe(&push, &reading("abc", CheckState::Pending), BOTH);
    assert!(!watch.finished("abc"));
    // Only runs waiting for approval: one may still start.
    watch.observe(&push, &reading("abc", CheckState::Skipped), BOTH);
    assert!(!watch.finished("abc"));
    watch.observe(&push, &reading("abc", CheckState::Failure), BOTH);
    assert!(watch.finished("abc"));
    // Started again.
    watch.observe(&push, &reading("abc", CheckState::Pending), BOTH);
    assert!(!watch.finished("abc"));
    assert!(!watch.finished("def"));
}

#[test]
fn says_nothing_for_a_run_first_seen_finished() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    for state in [CheckState::Failure, CheckState::Success] {
        assert_eq!(watch.observe(&push, &reading("abc", state), BOTH), None);
    }
    // Still finished on the next read: nothing either.
    assert_eq!(
        watch.observe(&push, &reading("abc", CheckState::Success), BOTH),
        None
    );
}

#[test]
fn a_run_started_after_the_push_counts_as_running_before() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    let quick = Reading {
        started_after_push: true,
        ..reading("abc", CheckState::Failure)
    };
    assert_eq!(watch.observe(&push, &quick, DEFAULT), Some(Outcome::Failed));
}

#[test]
fn tells_once_per_head_and_outcome() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    let steps = [
        (CheckState::Pending, None),
        (CheckState::Failure, Some(Outcome::Failed)),
        (CheckState::Failure, None),
        // Run again, and it fails again: already told.
        (CheckState::Pending, None),
        (CheckState::Failure, None),
        // Run again, and it passes: a new outcome.
        (CheckState::Pending, None),
        (CheckState::Success, Some(Outcome::Passed)),
        (CheckState::Pending, None),
        (CheckState::Success, None),
    ];
    for (state, told) in steps {
        assert_eq!(
            watch.observe(&push, &reading("abc", state), BOTH),
            told,
            "{state:?}"
        );
    }
}

#[test]
fn passing_is_told_only_when_asked() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    watch.observe(&push, &reading("abc", CheckState::Pending), DEFAULT);
    assert_eq!(
        watch.observe(&push, &reading("abc", CheckState::Success), DEFAULT),
        None
    );
    let none = Wants {
        failed: false,
        passed: false,
    };
    watch.observe(&push, &reading("abc", CheckState::Pending), none);
    assert_eq!(
        watch.observe(&push, &reading("abc", CheckState::Failure), none),
        None
    );
}

#[test]
fn only_the_pushed_head_is_watched() {
    let mut watch = CiWatch::default();
    let push = push("abc");
    // Someone else's commit on the branch, or one pushed from elsewhere.
    watch.observe(&push, &reading("def", CheckState::Pending), BOTH);
    assert_eq!(
        watch.observe(&push, &reading("def", CheckState::Failure), BOTH),
        None
    );
}

#[test]
fn the_log_keeps_the_latest_push_for_six_hours() {
    let mut log = PushLog::default();
    let start = Instant::now();
    let root = PathBuf::from("/work/engine");
    log.record(Push {
        at: start,
        ..push("abc")
    });
    log.record(Push {
        at: start + Duration::from_mins(5),
        ..push("def")
    });
    let later = start + Duration::from_mins(10);
    assert_eq!(
        log.latest(&root, "feature", later).map(|p| p.sha.as_str()),
        Some("def")
    );
    assert!(log.latest(&root, "main", later).is_none());
    assert!(
        log.latest(Path::new("/work/other"), "feature", later)
            .is_none()
    );
    assert!(
        log.latest(&root, "feature", start + Duration::from_mins(5) + WATCH_FOR)
            .is_none()
    );
}

fn run(id: u64, sha: &str, state: CheckState, created_at: &str) -> CiRun {
    CiRun {
        id,
        name: format!("ci {id}"),
        title: "Fix the parser".into(),
        branch: "feature".into(),
        sha: sha.into(),
        event: "push".into(),
        state,
        created_at: created_at.into(),
        url: String::new(),
        actor: None,
        awaiting_approval: false,
    }
}

#[test]
fn sums_up_the_runs_on_a_head() {
    // 2025-12-06T05:46:40Z
    let pushed = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
    let runs = [
        run(9, "abc", CheckState::Pending, "2025-12-06T05:47:00Z"),
        run(8, "abc", CheckState::Failure, "2025-12-06T05:46:50Z"),
        run(7, "old", CheckState::Success, "2025-12-01T00:00:00Z"),
    ];
    let (reading, open) = runs_state(&runs, "abc", pushed).unwrap();
    assert_eq!(reading.state, CheckState::Failure);
    assert!(reading.started_after_push);
    assert_eq!(open.id, 8);

    let runs = [
        run(9, "abc", CheckState::Success, "2025-12-06T05:47:00Z"),
        run(8, "abc", CheckState::Pending, "2025-12-06T05:30:00Z"),
    ];
    let (reading, open) = runs_state(&runs, "abc", pushed).unwrap();
    assert_eq!(reading.state, CheckState::Pending);
    assert!(!reading.started_after_push, "one started before the push");
    assert_eq!(open.id, 9);

    assert!(runs_state(&runs, "zzz", pushed).is_none());
}

#[test]
fn notification_tags_name_the_run() {
    let target = CiTarget {
        root: PathBuf::from("/work/my engine"),
        run: Some(42),
    };
    let ci = run(42, "abc", CheckState::Failure, "");
    let shown = system_notification(Outcome::Failed, "ada/engine", "feature", &target, Some(&ci));
    assert_eq!(shown.title.as_ref(), "CI failed · ada/engine");
    assert_eq!(shown.body.as_ref(), "feature · ci 42: Fix the parser");
    assert_eq!(tagged_target(&shown.tag), Some(target));
    let no_run = CiTarget {
        root: PathBuf::from("/work/engine"),
        run: None,
    };
    let shown = system_notification(Outcome::Passed, "ada/engine", "main", &no_run, None);
    assert_eq!(shown.title.as_ref(), "CI passed · ada/engine");
    assert_eq!(tagged_target(&shown.tag), Some(no_run));
    assert_eq!(tagged_target("bonsai.inbox\ngithub.com/ada\n31"), None);
}

#[gpui_kit::test]
fn clicking_a_ci_notification_asks_to_open_its_run(cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        let opens = opens(cx);
        assert!(respond("bonsai.ci\n42\n/work/engine", cx));
        assert_eq!(
            opens.update(cx, |opens, _| opens.take_pending_open()),
            Some(CiTarget {
                root: PathBuf::from("/work/engine"),
                run: Some(42),
            })
        );
        assert!(!respond("bonsai.inbox\ngithub.com/ada\n31", cx));
        assert_eq!(opens.update(cx, |opens, _| opens.take_pending_open()), None);
    });
}
