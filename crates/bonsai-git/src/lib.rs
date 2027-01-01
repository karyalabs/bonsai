//! Typed Git reads and operations for Bonsai.
//!
//! Every mutation and every network call runs the system `git` through
//! [`Git`], so hooks, signing, credential helpers and configuration behave as
//! they do in the user's terminal (ADR 2). Views never spawn processes; they go
//! through [`Repository`].

mod absorb;
mod anonymize;
mod archive;
mod bisect;
mod blame;
mod borrowed;
mod branch;
mod clone;
mod codeowners;
mod comment_char;
mod commit;
mod commit_tests;
mod compare;
mod config_list;
mod conflict;
mod conflict_forecast;
mod deleted;
mod diagnose;
mod diff;
mod disk_usage;
mod dropped;
mod duplicates;
mod error;
mod export_rules;
mod external_tool;
mod fetch_scope;
mod file_mode;
mod files;
mod flow;
mod guard;
mod identities;
mod ignored;
mod insights;
mod integrate;
mod join;
mod last_change;
mod lfs;
mod line_endings;
mod local_history;
mod log;
mod lost_files;
mod mailmap;
mod maintenance;
mod merge_preview;
mod merge_rules;
mod mirror;
mod moved;
mod nested;
mod notes_share;
mod offline;
mod only_here;
mod partial;
mod patch;
mod path;
mod pick_onto;
mod pull_head;
mod purge;
mod range_diff;
mod reach;
mod readable_diffs;
mod rebase;
mod rebase_plan;
mod recovery;
mod redact;
mod reflog;
mod release;
mod remote;
mod remote_head;
mod repo_settings;
mod repository;
mod request_pull;
mod rerere;
mod rerere_learn;
mod runner;
mod scaffold;
mod scratch_objects;
mod series;
mod skipped;
mod snapshot;
mod sparse;
mod stash;
mod stash_share;
mod submodule_conflict;
mod submodules;
mod subtree;
mod suggestion;
mod sync;
mod tag_check;
mod trailers;
mod undo;
mod undo_abort;
mod version;
mod word_diff;
mod worktree;
mod worktrees;

pub use absorb::{AbsorbPlan, AbsorbTarget};
pub use archive::{FetchedBundle, SavedBundle, archive_format, archive_name};
pub use bisect::{BisectCommit, BisectGoal, BisectMark, BisectScope, BisectState, BisectVerdict};
pub use blame::{
    Blame, BlameCommit, BlameLine, BlameMoves, IGNORE_REVS_FILE, LineFate, count_ignored_revs,
    parse_porcelain,
};
pub use branch::{CheckoutBlocker, StaleBranch, StaleReason, is_valid_ref_name};
pub use clone::{
    CLONE_BUNDLE_URI_SINCE, CloneOptions, CloneProgress, RemoteRefs, bundle_start_problem,
    clone_name,
};
pub use codeowners::{CODEOWNERS_PATHS, CodeOwners};
pub use commit::{CommitOptions, Signing};
pub use commit_tests::{
    MOST_COMMITS, TEST_WORKTREE_PREFIX, TEST_WORKTREE_REASON, TestCommit, TestEvent, TestOptions,
    TestOutcome, TestRange, TestResult, plain_text, without_shell_noise,
};
pub use compare::Comparison;
pub use config_list::{ConfigEntry, ConfigScope, NewSettingScope};
pub use conflict::{Conflict, Resolution, Segment, parse_conflicts, resolve_conflicts, side_name};
pub use conflict_forecast::{
    ConflictForecast, FORECAST_SINCE, Forecast, ForecastBranch, ForecastPair, ForecastProgress,
};
pub use deleted::{DeletedFile, parse_deleted};
pub use diagnose::{ConnectionProblem, ConnectionReport, ConnectionSetting, Transport};
pub use diff::{
    DiffAlgorithm, DiffOptions, DiffOutput, DiffTarget, FileVersion, LineCount, LineCounts,
    REMERGE_DIFF_SINCE, Whitespace, parse_numstat,
};
pub use disk_usage::{BranchUsage, DiskUsage};
pub use dropped::DroppedStash;
pub use duplicates::{
    DuplicateCopy, DuplicateFix, DuplicateGroup, Duplicates, MOST_DUPLICATE_CHECKS,
};
pub use error::{Error, Result};
pub use export_rules::{
    ExportRule, ExportRuleKind, ExportRules, USUALLY_LEFT_OUT, attribute_pattern, literal_pattern,
};
pub use external_tool::{EXTERNAL_TOOLS, ExternalTool};
pub use fetch_scope::FetchScope;
pub use file_mode::file_is_executable;
pub use files::{GrepHit, GrepQuery, GrepResults};
pub use flow::{FlowBranch, FlowConfig, FlowKind};
pub use guard::{CommitWarning, LARGE_FILE, added_lines};
pub use identities::{FolderIdentity, folder_pattern};
pub use ignored::{IgnoreSource, IgnoredEntry, parse_ignored};
pub use insights::{
    CHURN_LIMIT, ChurnCommit, Insights, InsightsAuthor, InsightsCommit, civil_from_days,
    days_from_civil,
};
pub use integrate::{
    BranchMerges, CherryPick, Integration, MergeMode, MergeOptions, OCTOPUS_CONFLICT,
    OperationAction, ResetMode, Side, UNRELATED_HISTORIES, UNRELATED_IN_SEVERAL, UPDATE_REFS_SINCE,
    UpstreamRewrite,
};
pub use join::{JoinPlan, Joined};
pub use last_change::{LastChange, all_last_changes};
pub use lfs::{
    LfsLock, LfsPointer, LfsPruneBlocker, LfsStorage, lfs_pattern_for, lfs_patterns,
    parse_lfs_locks, parse_lfs_patch, parse_lfs_pointer, parse_prune_dry_run,
};
pub use line_endings::{
    LineEndings, convert_line_endings, line_ending_only_change, line_endings_of_file,
};
pub use local_history::{
    HISTORY_REFS, LocalSnapshot, SCRATCH_PREFIX, SnapshotChange, SnapshotFile,
};
pub use log::{
    CommitDetails, CommitInfo, FunctionAt, FunctionLines, LineRange, LogFilter, LogReader,
    LogScope, SignatureStatus,
};
pub use lost_files::{LostFile, LostFiles};
pub use mailmap::MailmapSeparated;
pub use maintenance::{
    FreeHistoryBlocker, ObjectCheck, PathIndex, StorageStats, parse_count_objects, parse_fsck,
};
pub use merge_preview::{
    BranchCommit, COPIES_CHECKED, CopyCheck, MergePreview, REBASE_PREVIEW_SINCE, RebasePreview,
    RebaseStop, Replay,
};
pub use merge_rules::{MergeRule, MergeSetting};
pub use mirror::CopyPlan;
pub use moved::{MovedLines, moved_lines};
pub use nested::NestedRepository;
pub use notes_share::NotesGot;
pub use offline::{
    OfflineFailure, OfflineFiles, OfflineLfs, OfflinePlan, OfflineReadiness, OfflineScope,
};
pub use only_here::{OnlyHere, UnpushedBranch, Upstream, WorktreeWork, is_local_url};
pub use partial::{BACKFILL_SINCE, MissingFiles};
pub use patch::{ApplyMode, LinePosition, LineSide, PatchHunks, hunk_changes, partial_patch};
pub use pick_onto::{PICK_ONTO_SINCE, PickedOnto, RebasedElsewhere};
pub use pull_head::{
    MOST_PULL_FETCH, MOST_PULL_HEADS, MOST_PULL_PATCH, PULL_HEADS_FILE, PULL_REFS, PullFetch,
    PullFetched, PullLimits, PullPatch, PullStop, pull_base_ref, pull_head_ref,
};
pub use purge::{
    AuthorReport, AuthorScan, AuthorStep, HistoryIdentity, HistoryScan, Identity, LFS_DETACHED,
    LfsCandidate, LfsHistoryScan, LfsMigrateReport, LfsMigrateStep, PurgeBlocker, PurgeReport,
    PurgeScan, PurgeStep, PurgeTarget, RefChange, ScanFinding, ScanOptions, ScanReason,
    SplitReport, credentials_in, format_bytes, is_extension_pattern, sensitive_name,
};
pub use range_diff::{
    BranchVersion, RemoteVersions, VersionChange, VersionCommit, parse_range_diff,
};
pub use reach::{CommitReach, MergedIn};
pub use readable_diffs::{
    READABLE_KINDS, ReadableKind, ReadableState, readable_kind_for, tool_available,
};
pub use rebase::{
    RebaseAction, RebaseStep, amended_message, autosquash, is_commit_date, rebase_todo,
    rebase_todo_running,
};
pub use rebase_plan::RebasePlan;
pub use recovery::{
    LockCheck, check_lock, dubious_ownership, lock_age, lock_file_in, remove_stale_lock,
    trust_folder,
};
pub use reflog::{LastPull, ReflogAction, ReflogEntry};
pub use release::ReleaseDraft;
pub use remote::RemoteFailure;
pub use remote_head::{DefaultMoved, defaults_moved};
pub use repo_settings::{ConfigValue, Hook, RepoSettings, RepoSettingsEdit, SigningChoice};
pub use repository::Repository;
pub use rerere_learn::{LEARN_FROM_MERGES, LearnProgress, LearnedResolutions};
pub use runner::{
    ASKPASS_MODE_ENV, CancelToken, CommandLog, CommandRecord, Git, GitCommand, Output,
    OutputStream, kill_group, shell_process_group,
};
pub use scaffold::{IgnoreTemplate, License, NewRepository, is_empty_or_missing};
pub use series::{CoverLetter, PreviousSeries, SeriesOptions, SeriesPlan};
pub use snapshot::{
    Branch, Change, ChangeKind, ConflictKind, EntryStatus, FileModes, Head, InProgress, Oid,
    PushTarget, Remote, RemoteBranch, Snapshot, Stash, Summary, Tag, Tracking,
};
pub use sparse::{SPARSE_INDEX_SINCE, SparseCheckout, parse_sparse_list, without_nested};
pub use stash::{StashContents, StashOptions, stash_diff, stash_prefix, stash_title};
pub use submodule_conflict::{PinnedCommit, SubmoduleCheckout, SubmoduleConflict, SubmoduleFolder};
pub use submodules::{
    Submodule, SubmoduleCommit, SubmoduleMove, SubmoduleState, parse_submodule_patch,
    parse_submodule_status,
};
pub use subtree::{
    Subtree, SubtreeAction, parse_subtree_dirs, subtree_folder_for, subtree_prefix_problem,
};
pub use sync::{
    Progress, PullMode, PushRequest, RemoteTag, RewrittenBranch, SUBMODULE_PUSH_REFUSED,
    SyncFailure, TagSync,
};
pub use tag_check::{CommitSignatureCheck, TagCheck, TagSignature};
pub use trailers::{TRAILER_KINDS, TRAILER_VALUES, TrailerKind};
pub use undo::{
    FileBackup, FileConflict, HeadRef, RefState, Undo, UndoProgress, UndoReset, UndoStep, plan_undo,
};
pub use undo_abort::{SavedOperation, undo_abort};
pub use version::GitVersion;
pub use word_diff::{WordFile, WordHunk, WordKind, WordLine, parse_word_diff};
pub use worktree::{IgnoreRule, case_collisions, move_problem};
pub use worktrees::{NewWorktree, Worktree, parse_worktrees};
