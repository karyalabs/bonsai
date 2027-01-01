//! Every integration test of `bonsai-providers`, as one program: it links once and runs
//! its tests in parallel. A program per file linked and ran one after another.
//!
//! A new file here needs a `mod` line; `every_file_is_in_the_suite` fails
//! without it. Run one file with `cargo test -p bonsai-providers --test suite <file>::`.

mod attachments;
mod azure_devops;
mod bitbucket;
mod check_runs;
mod ci_artifacts;
mod ci_runs;
mod commit_pulls;
mod deployment_approvals;
mod discovery;
mod draft_reviews;
mod gitea;
mod github;
mod gitlab;
mod involved;
mod item_search;
mod labels;
mod line_ranges;
mod line_threads;
mod long_lists;
mod merge_blockers;
mod merge_options;
mod merge_readiness;
mod notifications;
mod pull_commits;
mod pull_inbox;
mod rate_limits;
mod recorded;
mod releases;
mod reviewers;
mod reviews;
mod ssh_keys;
mod start_runs;
mod timeline_events;
mod token_info;
mod unanswered_reads;
mod viewed_files;

/// Each file has a plain `mod` line, with no `cfg` or comment that could
/// leave it out, and no folder hides files from this check.
#[test]
fn every_file_is_in_the_suite() {
    let (_, rest) = include_str!("main.rs").split_once("\nmod ").unwrap();
    let (mods, _) = rest.split_once("\n\n").unwrap();
    let mods = mods
        .lines()
        .map(|line| line.trim_start_matches("mod ").trim_end_matches(';'))
        .collect::<std::collections::BTreeSet<_>>();
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/suite");
    let files = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .inspect(|path| {
            let name = path.file_name().unwrap();
            assert!(path.is_file() || name == "recorded", "{name:?} is a folder");
        })
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_owned())
        .filter(|name| name != "main")
        .collect::<Vec<_>>();
    assert_eq!(
        mods.into_iter().collect::<Vec<_>>(),
        {
            let mut files = files;
            files.sort();
            files
        },
        "a file in tests/suite has no `mod` line in main.rs, so its tests never run"
    );
}
