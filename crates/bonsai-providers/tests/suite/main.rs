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

#[test]
fn every_file_is_in_the_suite() {
    let suite = include_str!("main.rs");
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/suite");
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        assert!(
            name == "main" || suite.lines().any(|line| line == format!("mod {name};")),
            "tests/suite/{name} has no `mod {name};` line in main.rs, so its tests never run"
        );
    }
}
