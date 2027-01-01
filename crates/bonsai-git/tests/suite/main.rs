//! Every integration test of `bonsai-git`, as one program: it links once and runs
//! its tests in parallel. A program per file linked and ran one after another.
//!
//! A new file here needs a `mod` line; `every_file_is_in_the_suite` fails
//! without it. Run one file with `cargo test -p bonsai-git --test suite <file>::`.

mod absorb;
mod anonymize;
mod archive;
mod authors;
mod bisect;
mod blame;
mod borrowed;
mod branch;
mod clone;
mod commit;
mod commit_tests;
mod compare;
mod config_list;
mod conflict;
mod conflict_forecast;
mod covering;
mod deleted;
mod diagnose;
mod diff;
mod diff_copies;
mod disk_usage;
mod dropped;
mod duplicates;
mod export_rules;
mod external_tool;
mod fetch_scope;
mod file_mode;
mod files;
mod flow;
mod free_recovery;
mod guard;
mod identities;
mod ignored;
mod insights;
mod integrate;
mod join;
mod last_change;
mod lfs;
mod lfs_history;
mod lfs_kept;
mod lfs_locks;
mod line_endings;
mod literal_names;
mod local_history;
mod log;
mod lost_files;
mod mailmap;
mod maintenance;
mod merge_preview;
mod merge_rules;
mod mirror;
mod move_path;
mod nested;
mod notes_share;
mod offline;
mod only_here;
mod partial;
mod patch;
mod pick_onto;
mod pull_head;
mod purge;
mod range_diff;
mod reach;
mod readable_diffs;
mod rebase;
mod record;
mod recovery;
mod reflog;
mod release;
mod remote_head;
mod repo_settings;
mod repository;
mod request_pull;
mod rerere;
mod rerere_learn;
mod rewrite_notes;
mod scaffold;
mod series;
mod since_last_look;
mod skipped;
mod snapshot;
mod sparse;
mod split;
mod stash;
mod stash_share;
mod submodules;
mod subtree;
mod sync;
mod tag_check;
mod undo;
mod worktree;
mod worktree_work;
mod worktrees;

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
