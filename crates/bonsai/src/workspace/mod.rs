//! The main window: repository tabs, the sidebar, the list and detail panes,
//! and the command palette.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

mod branch_picker;
mod branch_versions;
mod check;
mod clean_up;
mod clone;
mod conflict_forecast;
mod duplicates;
mod export_rules;
pub(crate) mod fetch_all;
mod file_picker;
mod git_flow;
mod hook_doctor;
pub mod learn_resolutions;
mod local_history;
mod lost_files;
mod new_repo;
mod offline;
mod only_here;
mod optimize;
mod palette;
mod readable_diffs;
mod remove_ignored;
mod restore_deleted;
mod run_alias;
mod test_commits;
pub(crate) mod title_bar;
mod tools_hub;

use bonsai_git::{DiffTarget, Git, Oid, Repository, Snapshot, Summary};
pub use branch_picker::{BranchChoice, branch_items, parse_choice};
pub use branch_versions::{BranchVersionsDialog, BranchVersionsEvent, tally};
pub use check::{CheckDialog, CheckEvent, CheckStatus};
pub use clean_up::{CleanUpDialog, CleanUpEvent};
pub use clone::{CloneDialog, CloneEvent};
pub use conflict_forecast::{ConflictForecastDialog, ConflictForecastEvent};
pub use duplicates::{DuplicatesDialog, DuplicatesEvent};
pub use export_rules::{ExportRulesDialog, ExportRulesEvent};
pub use file_picker::file_items;
pub use git_flow::{GIT_FLOW, GitFlowDialog, GitFlowEvent, GitFlowStatus};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, ExternalPaths, FocusHandle, Focusable, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, OperatingSystem, ParentElement as _,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _, Styled,
    StyledImage as _, Subscription, Task, Window, div, img, prelude::FluentBuilder as _, px,
};
pub use hook_doctor::{HookDoctorDialog, HookDoctorEvent};
pub use learn_resolutions::{LearnResolutionsDialog, LearnResolutionsEvent};
pub use local_history::{LocalHistoryDialog, LocalHistoryEvent};
pub use lost_files::{LostFilesDialog, LostFilesEvent, matches_lost_filter, suggested_name};
pub use new_repo::{NewRepoDialog, NewRepoEvent};
pub use offline::{OfflineDialog, OfflineEvent, PREPARE_OFFLINE};
pub use only_here::{OnlyHereDialog, OnlyHereEvent, RepositoryCheck};
pub use optimize::{OPTIMIZE, OptimizeDialog, OptimizeEvent, OptimizeStatus};
pub use readable_diffs::{ReadableDiffsDialog, ReadableDiffsEvent};
pub use remove_ignored::{RemoveIgnoredDialog, RemoveIgnoredEvent};
pub use restore_deleted::{RestoreDeletedDialog, RestoreDeletedEvent, matches_filter};
pub use run_alias::{RunAliasDialog, RunAliasEvent, alias_command};
pub use test_commits::{RowState, TestCommitsDialog, TestCommitsEvent};
pub use title_bar::BranchSummary;

use crate::{
    accounts::Accounts,
    accounts_sheet::{AccountsEvent, AccountsSheet},
    activity_panel::ActivityPanel,
    app_sheets::AppSheet,
    authors_sheet::{AuthorsEvent, AuthorsSheet},
    bisect_bar::{BisectBar, BisectEvent},
    branch_pull::BranchPull,
    changes::{ChangesEvent, ChangesView},
    commands,
    commit_pulls::CommitPulls,
    compare_view::{CompareEvent, CompareView, SinceReview},
    conflict_view::ConflictView,
    connection_sheet::{ConnectionEvent, ConnectionSheet},
    create_pull_sheet::{CreatePullEvent, CreatePullSheet},
    diff_pane::{DiffPane, DiffPaneEvent},
    files::{FilesEvent, FilesView, Revision},
    git_settings_sheet::{GitSettingsEvent, GitSettingsSheet},
    global_inbox_view::{GlobalInboxEvent, GlobalInboxView},
    history::{EditCommits, HistoryEvent, HistoryView},
    hosted::{HostedEnv, HostedEvent, HostedKind, HostedView},
    inbox_view::{InboxEvent, InboxScope, InboxView},
    insights_view::{InsightsEvent, InsightsView},
    lfs_sheet::{LfsEvent, LfsSheet},
    new_issue_sheet::{NewIssueEvent, NewIssueSheet},
    publish_sheet::{PublishEvent, PublishSheet},
    purge_sheet::{PurgeEvent, PurgeSheet, backup_dir},
    rebase_sheet::{RebaseEvent, RebaseSheet},
    reflog_view::{ReflogEvent, ReflogView},
    refs::{RefDialog, RefsEvent, RefsPanel},
    release_sheet::{ReleaseEvent, ReleaseSheet},
    releases_view::{ReleasesEvent, ReleasesView},
    remote_browser::{RemoteBrowser, RemoteBrowserEvent},
    repo_settings_sheet::{RepoSettingsEvent, RepoSettingsSheet},
    repository::{RepositoryEvent, RepositoryModel, UndoNote},
    runs_view::{RunsEvent, RunsView},
    series_sheet::{SeriesEvent, SeriesSheet},
    session::Session,
    settings_sheet::{SettingsEvent, SettingsSheet},
    sync_bar::SyncBar,
    ui::{
        button::{Button, ButtonVariant},
        command::{CommandEvent, CommandState, command_dialog_popup},
        context_menu::context_menu,
        dialog::{DialogHandle, dialog, dialog_popup, dialog_with},
        empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
        kbd::{Kbd, format_shortcut},
        menu::{MenuItem, MenuState},
        resizable::{PaneLimits, Resizable},
        sidebar::{Sidebar, SidebarItem, sidebar_badge, sidebar_group_label},
        tabs::{Tab, Tabs},
        theme::{ThemeMode, UiColors, UiTheme},
        toast::{Notice, ToastPlacement, ToastState},
    },
    updater::{Status as UpdateStatus, Updater, UpdaterEvent},
};

/// Which view fills the list pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Changes,
    History,
    Files,
    Compare,
    Insights,
    Reflog,
    Activity,
    PullRequests,
    Issues,
    Runs,
    Releases,
    Inbox,
    /// Every tool beyond the daily loop, on one page.
    Tools,
}

/// A sheet a view asked the workspace to open.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SheetRequest {
    Accounts,
    CleanUp,
    CreatePull,
    NewIssue,
    /// Check Connection, to this remote or the usual one.
    Connection(Option<String>),
    /// Save as Patch Series, for these commits, newest first.
    PatchSeries(Vec<bonsai_git::Oid>),
    /// Review Since Last Look, for this remote branch.
    SinceLastLook(String),
}

impl Section {
    /// Whether the section is the Tools page or a view opened from it.
    fn is_tool(self) -> bool {
        matches!(
            self,
            Self::Tools | Self::Compare | Self::Insights | Self::Reflog | Self::Activity
        )
    }

    /// The name a view opened from Tools shows beside its way back.
    fn tool_title(self) -> Option<&'static str> {
        match self {
            Self::Compare => Some("Compare Branches"),
            Self::Insights => Some("Insights"),
            Self::Reflog => Some("Recover Lost Commits"),
            Self::Activity => Some("Command Log"),
            _ => None,
        }
    }

    fn hosted(self) -> Option<HostedKind> {
        match self {
            Self::PullRequests => Some(HostedKind::PullRequests),
            Self::Issues => Some(HostedKind::Issues),
            _ => None,
        }
    }
}

struct RepositoryTab {
    id: u64,
    title: SharedString,
    model: Entity<RepositoryModel>,
    changes: Entity<ChangesView>,
    diff: Entity<DiffPane>,
    /// The current branch's open pull request, for the title bar.
    branch_pull: Entity<BranchPull>,
    refs: Entity<RefsPanel>,
    sync: Entity<SyncBar>,
    bisect: Entity<BisectBar>,
    activity: Entity<ActivityPanel>,
    history: Entity<HistoryView>,
    files: Entity<FilesView>,
    reflog: Entity<ReflogView>,
    insights: Entity<InsightsView>,
    compare: Entity<CompareView>,
    conflict: Entity<ConflictView>,
    /// The pull requests that hold commits, for History and its details.
    commit_pulls: Entity<CommitPulls>,
    /// Built the first time their section opens.
    pulls: Option<(Entity<HostedView>, Subscription)>,
    issues: Option<(Entity<HostedView>, Subscription)>,
    runs: Option<(Entity<RunsView>, Subscription)>,
    releases: Option<(Entity<ReleasesView>, Subscription)>,
    inbox: Entity<InboxView>,
    _inbox_events: Subscription,
    _events: Subscription,
    _history_events: Subscription,
    _changes_events: Subscription,
    _conflict_notes: Subscription,
    _refs_events: Subscription,
    _diff_events: Subscription,
    _files_events: Subscription,
    _reflog_events: Subscription,
    _insights_events: Subscription,
    _compare_events: Subscription,
    _bisect_events: Subscription,
}

#[allow(clippy::struct_excessive_bools)]
pub struct Workspace {
    git: Result<Git, SharedString>,
    tabs: Vec<RepositoryTab>,
    active: usize,
    next_tab_id: u64,
    section: Section,
    session: Session,
    session_path: Option<PathBuf>,
    palette: DialogHandle,
    /// Bumped each time the palette opens, so it's built fresh with what's
    /// worth doing now.
    palette_generation: u64,
    /// Connected accounts, read at most every few seconds, for the hosted
    /// pages' sign-in state.
    connected: std::cell::RefCell<Option<(Instant, Vec<crate::accounts::Connected>)>>,
    palette_suggestions: Vec<palette::Suggestion>,
    /// Commands the palette leaves out for the active repository, such as
    /// New Issue on a host with no issue tracker.
    palette_hidden: Vec<&'static str>,
    /// The open repository's Git aliases when the palette opened, `(name,
    /// definition)`.
    palette_aliases: Vec<(String, String)>,
    run_alias_handle: DialogHandle,
    hook_doctor_handle: DialogHandle,
    hook_doctor: Option<(Entity<HookDoctorDialog>, Subscription)>,
    run_alias: Option<(Entity<RunAliasDialog>, Subscription)>,
    clone_handle: DialogHandle,
    clone: Option<Entity<CloneDialog>>,
    clone_events: Option<Subscription>,
    new_repo_handle: DialogHandle,
    new_repo: Option<Entity<NewRepoDialog>>,
    new_repo_events: Option<Subscription>,
    purge_handle: DialogHandle,
    purge: Option<Entity<PurgeSheet>>,
    purge_events: Option<Subscription>,
    authors_handle: DialogHandle,
    authors: Option<(Entity<AuthorsSheet>, Subscription)>,
    lfs_handle: DialogHandle,
    lfs: Option<(Entity<LfsSheet>, Subscription)>,
    rebase_handle: DialogHandle,
    rebase: Option<Entity<RebaseSheet>>,
    rebase_events: Option<Subscription>,
    /// Edit Commits asked for from History, opened on the next render.
    rebase_request: Option<(Entity<RepositoryModel>, EditCommits)>,
    accounts_handle: DialogHandle,
    accounts: Option<Entity<AccountsSheet>>,
    accounts_events: Option<Subscription>,
    settings_handle: DialogHandle,
    settings: Option<(Entity<SettingsSheet>, Subscription)>,
    repo_settings_handle: DialogHandle,
    git_settings_handle: DialogHandle,
    connection_handle: DialogHandle,
    series_handle: DialogHandle,
    clean_up_handle: DialogHandle,
    clean_up: Option<(Entity<CleanUpDialog>, Subscription)>,
    remove_ignored_handle: DialogHandle,
    remove_ignored: Option<(Entity<RemoveIgnoredDialog>, Subscription)>,
    restore_deleted_handle: DialogHandle,
    restore_deleted: Option<(Entity<RestoreDeletedDialog>, Subscription)>,
    lost_files_handle: DialogHandle,
    lost_files: Option<(Entity<LostFilesDialog>, Subscription)>,
    readable_diffs_handle: DialogHandle,
    conflict_forecast_handle: DialogHandle,
    export_rules_handle: DialogHandle,
    export_rules: Option<(Entity<ExportRulesDialog>, Subscription)>,
    offline_handle: DialogHandle,
    offline: Option<(Entity<OfflineDialog>, Subscription)>,
    test_commits_handle: DialogHandle,
    duplicates_handle: DialogHandle,
    duplicates: Option<(Entity<DuplicatesDialog>, Subscription)>,
    test_commits: Option<(Entity<TestCommitsDialog>, Subscription)>,
    conflict_forecast: Option<(Entity<ConflictForecastDialog>, Subscription)>,
    readable_diffs: Option<(Entity<ReadableDiffsDialog>, Subscription)>,
    learn_resolutions_handle: DialogHandle,
    learn_resolutions: Option<(Entity<LearnResolutionsDialog>, Subscription)>,
    local_history_handle: DialogHandle,
    local_history: Option<(Entity<LocalHistoryDialog>, Subscription)>,
    only_here_handle: DialogHandle,
    only_here: Option<(Entity<OnlyHereDialog>, Subscription)>,
    branch_versions_handle: DialogHandle,
    branch_versions: Option<(Entity<BranchVersionsDialog>, Subscription)>,
    optimize_handle: DialogHandle,
    check_handle: DialogHandle,
    check: Option<(Entity<CheckDialog>, Subscription)>,
    optimize: Option<(Entity<OptimizeDialog>, Subscription)>,
    git_flow_handle: DialogHandle,
    git_flow: Option<(Entity<GitFlowDialog>, Subscription)>,
    repo_settings: Option<(Entity<RepoSettingsSheet>, Subscription)>,
    git_settings: Option<(Entity<GitSettingsSheet>, Subscription)>,
    connection: Option<(Entity<ConnectionSheet>, Subscription)>,
    series: Option<(Entity<SeriesSheet>, Subscription)>,
    /// Fetches open repositories every few minutes, as Settings says.
    auto_fetch: Option<Task<()>>,
    publish_handle: DialogHandle,
    publish: Option<(Entity<PublishSheet>, Subscription)>,
    create_pull_handle: DialogHandle,
    create_pull: Option<(Entity<CreatePullSheet>, Subscription)>,
    /// The branch and title the next New Pull Request opens for, instead
    /// of the current branch: one made from a commit in History.
    create_pull_request_for: Option<(String, String)>,
    new_issue_handle: DialogHandle,
    new_issue: Option<(Entity<NewIssueSheet>, Subscription)>,
    /// The Welcome screen's remote repositories, built on first show and
    /// again after the accounts change.
    remote_browser: Option<(Entity<RemoteBrowser>, Subscription)>,
    /// Each recent repository's branch and changes, for the Welcome screen.
    recent_summaries: HashMap<PathBuf, Summary>,
    recent_summaries_task: Option<Task<()>>,
    recent_summaries_at: Option<Instant>,
    /// Stops Fetch All Repositories, while it runs.
    fetch_all: Option<bonsai_git::CancelToken>,
    /// A path to open Purge from History for on the next render.
    purge_requested: Option<PathBuf>,
    /// Repositories to open once the named operation in the given tab's
    /// repository succeeds.
    open_after: Vec<(gpui_kit::EntityId, SharedString, PathBuf)>,
    /// A line to add to the done notice of the named operation in the
    /// given tab's repository, filled in as it runs.
    note_after: Vec<(gpui_kit::EntityId, SharedString, NoteSlot)>,
    /// Text to copy once the named operation in the given tab's
    /// repository succeeds, filled in as it runs.
    copy_after: Vec<(gpui_kit::EntityId, SharedString, NoteSlot)>,
    /// A tag a release was asked for, opened on the next render.
    release_requested: Option<String>,
    /// A release the Releases view asked to edit.
    release_edit_requested: Option<bonsai_providers::Release>,
    release_handle: DialogHandle,
    release: Option<(Entity<ReleaseSheet>, Subscription)>,
    /// Accounts and HTTP for pull requests and issues; built when first
    /// needed unless a test set them.
    hosted_env: Option<HostedEnv>,
    /// Every account's inbox: the Inbox's Everywhere list, and the card on
    /// Welcome. Only when the app reads them (not in most tests).
    everywhere: Option<(Entity<GlobalInboxView>, Subscription)>,
    welcome_inbox: Option<(Entity<GlobalInboxView>, Subscription)>,
    global_inbox_events: Vec<Subscription>,
    /// A sheet a view asked for, opened on the next render.
    sheet_request: Option<SheetRequest>,
    /// Shows the welcome screen in place of the active tab (New Tab).
    welcome: bool,
    message: Option<SharedString>,
    /// A message that came from a failed operation, whose command the
    /// activity log has; the banner offers Show Details while it shows.
    message_details: Option<SharedString>,
    /// The message for the folder Git last refused to open because another
    /// account owns it, that folder, and the path that was being opened.
    untrusted: Option<(SharedString, PathBuf, PathBuf)>,
    /// The message last shown as a toast, so each one is shown once.
    toasted: Option<SharedString>,
    toasts: Entity<ToastState>,
    repo_menu: Entity<MenuState>,
    /// The menu a right-click on a tab opens.
    tab_menu: Entity<MenuState>,
    repo_menu_key: title_bar::RepoMenuKey,
    branch_handle: DialogHandle,
    file_handle: DialogHandle,
    file_picker: Option<(Entity<CommandState>, Subscription)>,
    branch_picker: Option<(Entity<CommandState>, Subscription)>,
    watch: bool,
    focus: FocusHandle,
    /// About, Software Update, What's New or Keyboard Shortcuts.
    app_sheet_handle: DialogHandle,
    app_sheet: Option<AppSheet>,
    updater_events: Vec<Subscription>,
    /// Saves the window's frame a moment after it stops moving.
    window_save: Option<Task<()>>,
    window_bounds: Option<Subscription>,
    /// The tab and section whose hosted screen was last shown: see
    /// [`Self::sync_hosted_shown`].
    hosted_shown: Option<(u64, Section)>,
    /// A hosted screen was left: the keyboard comes back to the window as
    /// it next draws if it was in one of that screen's boxes, which GPUI
    /// leaves it on though they no longer draw.
    refocus_from_hosted: bool,
    /// A hosted screen was asked for by its command: its list takes the
    /// keyboard as it next draws, so ↑ and ↓ move through it.
    focus_hosted_list: bool,
    /// Whether the window is in front of others, for a hosted screen
    /// built while it isn't: see [`Self::ensure_runs`].
    in_front: bool,
    /// Reads the pull requests or issues shown again when the window comes
    /// back to the front after a while.
    _window_activation: Subscription,
}

impl Workspace {
    /// Builds the window's root view, reopening the tabs `session` lists.
    /// `session_path` is where changes are saved; `None` keeps them in memory.
    pub fn new(
        session: Session,
        session_path: Option<PathBuf>,
        watch: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let git = Git::locate(crate::settings::get(cx).git_path.as_deref())
            .map(crate::askpass::configure)
            .map_err(|error| SharedString::from(error.to_string()));
        // Reading the shell's PATH runs its startup files: in the
        // background, and Git picks it up once it's read.
        if let Ok(git) = &git
            && crate::settings::get(cx).git_uses_shell_path
        {
            let git = git.clone();
            let path = cx.background_spawn(async move { crate::custom_commands::shell_path() });
            cx.spawn(async move |_, cx| {
                let path = path.await;
                // Unless it was turned off while the shell was starting.
                cx.update(|cx| {
                    if path.is_some() && crate::settings::get(cx).git_uses_shell_path {
                        git.use_path(path);
                    }
                });
            })
            .detach();
        }
        let mut this = Self {
            git,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 0,
            section: Section::Changes,
            session: session.clone(),
            session_path,
            palette: DialogHandle::new(false),
            palette_generation: 0,
            connected: std::cell::RefCell::new(None),
            palette_suggestions: Vec::new(),
            palette_hidden: Vec::new(),
            palette_aliases: Vec::new(),
            run_alias_handle: DialogHandle::new(false),
            hook_doctor_handle: DialogHandle::new(false),
            hook_doctor: None,
            run_alias: None,
            clone_handle: DialogHandle::new(false),
            clone: None,
            clone_events: None,
            new_repo_handle: DialogHandle::new(false),
            new_repo: None,
            new_repo_events: None,
            purge_handle: DialogHandle::new(false),
            purge: None,
            purge_events: None,
            authors_handle: DialogHandle::new(false),
            authors: None,
            lfs_handle: DialogHandle::new(false),
            lfs: None,
            rebase_handle: DialogHandle::new(false),
            rebase: None,
            rebase_events: None,
            rebase_request: None,
            accounts_handle: DialogHandle::new(false),
            accounts: None,
            accounts_events: None,
            settings_handle: DialogHandle::new(false),
            repo_settings_handle: DialogHandle::new(false),
            git_settings_handle: DialogHandle::new(false),
            connection_handle: DialogHandle::new(false),
            series_handle: DialogHandle::new(false),
            clean_up_handle: DialogHandle::new(false),
            clean_up: None,
            remove_ignored_handle: DialogHandle::new(false),
            remove_ignored: None,
            restore_deleted_handle: DialogHandle::new(false),
            restore_deleted: None,
            lost_files_handle: DialogHandle::new(false),
            only_here_handle: DialogHandle::new(false),
            only_here: None,
            lost_files: None,
            readable_diffs_handle: DialogHandle::new(false),
            conflict_forecast_handle: DialogHandle::new(false),
            export_rules_handle: DialogHandle::new(false),
            export_rules: None,
            offline_handle: DialogHandle::new(false),
            offline: None,
            test_commits_handle: DialogHandle::new(false),
            duplicates_handle: DialogHandle::new(false),
            duplicates: None,
            test_commits: None,
            conflict_forecast: None,
            readable_diffs: None,
            learn_resolutions_handle: DialogHandle::new(false),
            learn_resolutions: None,
            local_history_handle: DialogHandle::new(false),
            local_history: None,
            branch_versions_handle: DialogHandle::new(false),
            branch_versions: None,
            optimize_handle: DialogHandle::new(false),
            check_handle: DialogHandle::new(false),
            check: None,
            optimize: None,
            git_flow_handle: DialogHandle::new(false),
            git_flow: None,
            repo_settings: None,
            git_settings: None,
            connection: None,
            series: None,
            settings: None,
            auto_fetch: None,
            publish_handle: DialogHandle::new(false),
            publish: None,
            create_pull_handle: DialogHandle::new(false),
            create_pull: None,
            create_pull_request_for: None,
            new_issue_handle: DialogHandle::new(false),
            new_issue: None,
            remote_browser: None,
            recent_summaries: HashMap::new(),
            recent_summaries_task: None,
            recent_summaries_at: None,
            fetch_all: None,
            purge_requested: None,
            open_after: Vec::new(),
            note_after: Vec::new(),
            copy_after: Vec::new(),
            release_requested: None,
            release_edit_requested: None,
            release_handle: DialogHandle::new(false),
            release: None,
            hosted_env: None,
            everywhere: None,
            welcome_inbox: None,
            global_inbox_events: Vec::new(),
            sheet_request: None,
            welcome: false,
            message: None,
            message_details: None,
            untrusted: None,
            toasted: None,
            toasts: cx.new(|cx| {
                let mut toasts = ToastState::new(cx);
                toasts.set_placement(ToastPlacement::BottomRight, cx);
                // Float above the bars at the foot of the detail pane, such
                // as the conflict editor's Save and Continue.
                toasts.set_inset(px(16.), px(60.), cx);
                toasts
            }),
            repo_menu: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(300.))),
            tab_menu: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(240.))),
            repo_menu_key: title_bar::RepoMenuKey::default(),
            branch_handle: DialogHandle::new(false),
            file_handle: DialogHandle::new(false),
            file_picker: None,
            branch_picker: None,
            watch,
            focus,
            app_sheet_handle: DialogHandle::new(false),
            app_sheet: None,
            updater_events: Vec::new(),
            window_save: None,
            window_bounds: None,
            hosted_shown: None,
            refocus_from_hosted: false,
            focus_hosted_list: false,
            in_front: window.is_window_active(),
            _window_activation: cx.observe_window_activation(
                window,
                |this: &mut Self, window, cx| {
                    let active = window.is_window_active();
                    this.in_front = active;
                    // What's watched while it runs (a pull request's
                    // checks, the CI runs) stops being read once the
                    // window has long been behind others.
                    for tab in &this.tabs {
                        if let Some((runs, _)) = &tab.runs {
                            runs.update(cx, |runs, cx| runs.set_in_front(active, cx));
                        }
                        tab.diff
                            .update(cx, |diff, cx| diff.set_in_front(active, cx));
                        if let Some((releases, _)) = &tab.releases {
                            releases.update(cx, |view, cx| view.set_in_front(active, cx));
                        }
                        for (view, _) in [&tab.pulls, &tab.issues].into_iter().flatten() {
                            view.update(cx, |view, cx| view.set_in_front(active, cx));
                        }
                    }
                    if active && let Some(view) = this.hosted_view() {
                        view.update(cx, HostedView::window_activated);
                    }
                    // CI Runs and Releases too: a run that started or a
                    // release published meanwhile shows without choosing
                    // the section again.
                    if active && let Some((_, section)) = this.hosted_showing(cx) {
                        if section == Section::Runs
                            && let Some(runs) = this.runs_view()
                        {
                            runs.update(cx, RunsView::window_activated);
                        }
                        if section == Section::Releases
                            && let Some(releases) = this.releases_view()
                        {
                            releases.update(cx, ReleasesView::window_activated);
                        }
                    }
                },
            ),
        };
        this.connect_global_inbox(window, cx);
        for path in &session.tabs {
            // A repository that moved or was deleted is dropped quietly; one
            // Git now refuses as another account's says so.
            if let Err(error) = this.open_path(path, false, cx)
                && this
                    .untrusted
                    .as_ref()
                    .is_some_and(|(message, ..)| *message == error)
            {
                this.message = Some(error);
            }
        }
        this.active = session.active_tab.min(this.tabs.len().saturating_sub(1));
        if watch {
            this.greet_update(cx);
            this.window_bounds = Some(cx.observe_window_bounds(window, |this, window, cx| {
                this.remember_window(window, cx);
            }));
        }
        this.save_session();
        this.load_account_hosts(cx);
        if let Some(updater) = crate::updater::get(cx) {
            this.updater_events = vec![
                cx.observe(&updater, |_, _, cx| cx.notify()),
                cx.subscribe_in(&updater, window, Self::on_updater_event),
            ];
        }
        // Only a watched window (the app, not tests) fetches on its own.
        if watch {
            this.auto_fetch = Some(cx.spawn(async move |this, cx| {
                let mut minutes = 0;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(60))
                        .await;
                    minutes += 1;
                    let Ok(()) = this.update(cx, |this, cx| {
                        let every = crate::settings::get(cx).auto_fetch_minutes;
                        if every > 0 && minutes >= every {
                            minutes = 0;
                            this.fetch_all_in_background(cx);
                        }
                    }) else {
                        break;
                    };
                }
            }));
        }
        this
    }

    /// Fetches every open repository quietly: a failure, such as being
    /// offline, shows in the activity log but not in the banner.
    pub fn fetch_all_in_background(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.model.update(cx, RepositoryModel::fetch_in_background);
        }
    }

    /// Opens the repository containing `path` in a new tab, or switches to its
    /// tab when it is already open.
    pub fn open_path(
        &mut self,
        path: &Path,
        save: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        let git = self.git.clone()?;
        let repository = Repository::discover(&git, path).map_err(|error| {
            let message = SharedString::from(error.to_string());
            if let bonsai_git::Error::DubiousOwnership(folder) = &error {
                self.untrusted = Some((message.clone(), folder.clone(), path.to_path_buf()));
            }
            message
        })?;
        let root = canonical(repository.root());
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| canonical(tab.model.read(cx).repository().root()) == root)
        {
            self.active = index;
        } else {
            let title = tab_title(repository.root());
            let watch = self.watch;
            let model = cx.new(|cx| RepositoryModel::new(repository, watch, cx));
            let events = cx.subscribe(&model, |this, model, event: &RepositoryEvent, cx| {
                match event {
                    RepositoryEvent::OperationFinished {
                        name,
                        error: Some(error),
                        quiet: false,
                        ..
                    } => {
                        let id = model.entity_id();
                        this.open_after
                            .retain(|(waiting, operation, _)| *waiting != id || operation != name);
                        this.note_after
                            .retain(|(waiting, operation, _)| *waiting != id || operation != name);
                        // Only this run's: another may be queued.
                        if let Some(index) = this
                            .copy_after
                            .iter()
                            .position(|(waiting, operation, _)| *waiting == id && operation == name)
                        {
                            this.copy_after.remove(index);
                        }
                        this.message = Some(error.clone());
                        this.message_details = Some(error.clone());
                    }
                    RepositoryEvent::OperationFinished {
                        name,
                        error: None,
                        quiet: false,
                        undo,
                    } => {
                        // A later success makes an earlier failure moot.
                        if this.message.is_some() && this.message == this.message_details {
                            this.message = None;
                        }
                        let id = model.entity_id();
                        let mut notice = finished_notice(name, undo, &model, cx);
                        if let Some(index) = this
                            .note_after
                            .iter()
                            .position(|(waiting, operation, _)| *waiting == id && operation == name)
                        {
                            let (_, _, slot) = this.note_after.remove(index);
                            let line = slot.lock().ok().and_then(|mut line| line.take());
                            if let Some(line) = line {
                                notice = Some(
                                    notice
                                        .unwrap_or_else(|| Notice::new(past_tense(name)))
                                        .description(line)
                                        .timeout(std::time::Duration::from_secs(12)),
                                );
                            }
                        }
                        if let Some(index) = this
                            .copy_after
                            .iter()
                            .position(|(waiting, operation, _)| *waiting == id && operation == name)
                        {
                            let (_, _, slot) = this.copy_after.remove(index);
                            if let Some(text) = slot.lock().ok().and_then(|mut text| text.take()) {
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                                notice = Some(
                                    Notice::new("Copied the pull request summary")
                                        .description(
                                            "Paste it into an email to the maintainers: it says where to pull from, what changed and who wrote it.",
                                        )
                                        .timeout(std::time::Duration::from_secs(8)),
                                );
                            }
                        }
                        if let Some(index) = this
                            .open_after
                            .iter()
                            .position(|(waiting, operation, _)| *waiting == id && operation == name)
                        {
                            let (_, _, path) = this.open_after.remove(index);
                            if let Err(error) = this.open_path(&path, true, cx) {
                                this.message = Some(error);
                            }
                            // The window now shows another repository, so
                            // say so, and where it is.
                            notice = Some(
                                Notice::new(past_tense(name))
                                    .timeout(std::time::Duration::from_secs(8))
                                    .action("Show in Finder", move |_, cx| cx.reveal_path(&path)),
                            );
                        }
                        if let Some(notice) = notice {
                            this.toasts.update(cx, |toasts, cx| {
                                toasts.dismiss(&SharedString::from("workspace.done"), cx);
                                toasts.push("workspace.done", notice, cx);
                            });
                        }
                    }
                    _ => {}
                }
                cx.notify();
            });
            let hosted_env = self.hosted_env();
            let in_front = self.in_front;
            let changes = cx.new(|cx| {
                let mut changes = ChangesView::new(model.clone(), cx);
                changes.set_hosted_env(hosted_env.clone(), cx);
                changes
            });
            let commit_pulls = cx.new(|cx| {
                let mut pulls = CommitPulls::new(model.clone());
                pulls.set_hosted_env(hosted_env.clone(), cx);
                pulls
            });
            let diff = cx.new(|cx| {
                let mut diff = DiffPane::new(model.clone(), cx);
                diff.set_hosted_env(hosted_env.clone());
                diff.set_commit_pulls(commit_pulls.clone(), cx);
                // Built behind other windows: its checks stop being read
                // in a while, as an older tab's do.
                diff.set_in_front(in_front, cx);
                diff
            });
            let branch_pull = cx.new(|cx| {
                let mut pull = BranchPull::new(model.clone(), cx);
                pull.set_hosted_env(hosted_env, cx);
                pull
            });
            cx.observe(&branch_pull, |_, _, cx| cx.notify()).detach();
            let inbox_env = self.hosted_env();
            let everywhere = self.everywhere_view();
            let inbox = cx.new(|cx| {
                let mut inbox = InboxView::new(model.clone(), cx);
                if let Some(view) = everywhere {
                    inbox.set_everywhere(view, cx);
                }
                inbox.set_hosted_env(inbox_env, cx);
                inbox
            });
            cx.observe(&inbox, |_, _, cx| cx.notify()).detach();
            let inbox_events = cx.subscribe(&inbox, |this, _, event: &InboxEvent, cx| {
                let (section, number) = match *event {
                    InboxEvent::OpenPull(number) => (Section::PullRequests, number),
                    InboxEvent::OpenIssue(number) => (Section::Issues, number),
                };
                this.show_hosted_item(section, number, cx);
            });
            let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
            refs.update(cx, |refs, cx| refs.set_pulls(branch_pull.clone(), cx));
            let sync = cx.new(|cx| SyncBar::new(model.clone(), cx));
            let bisect = cx.new(|cx| BisectBar::new(model.clone(), cx));
            let diff_target = diff.downgrade();
            let conflict = cx.new(|_| ConflictView::new(model.clone()));
            let conflict_target = conflict.downgrade();
            let stash_target = refs.downgrade();
            let model_id = model.entity_id();
            let conflict_notes = cx.subscribe(
                &conflict,
                move |this, _, note: &crate::conflict_view::NoteAfter, _| {
                    this.note_after
                        .push((model_id, note.operation.clone(), note.slot.clone()));
                },
            );
            let changes_events = cx.subscribe(
                &changes,
                move |this, _, event: &ChangesEvent, cx| match event {
                    ChangesEvent::Focused(target, title) => {
                        // History, Compare and Reflog show their own commits.
                        if !matches!(
                            this.section,
                            Section::History | Section::Compare | Section::Reflog
                        ) {
                            let _ = conflict_target.update(cx, |conflict, _| conflict.hide());
                            let _ = diff_target.update(cx, |diff, cx| {
                                diff.show(target.clone(), title.clone(), cx);
                            });
                        }
                    }
                    ChangesEvent::Conflict(path, kind) => {
                        let _ = conflict_target.update(cx, |conflict, cx| {
                            conflict.show(path.clone(), *kind, cx);
                        });
                        cx.notify();
                    }
                    ChangesEvent::Purge(path) => {
                        this.purge_requested = Some(path.clone());
                        cx.notify();
                    }
                    ChangesEvent::NoteAfter(note) => {
                        this.note_after
                            .push((model_id, note.operation.clone(), note.slot.clone()));
                    }
                    ChangesEvent::SearchHistory(search) => {
                        if let Some(history) =
                            this.tabs.get(this.active).map(|tab| tab.history.clone())
                        {
                            history.update(cx, |history, cx| history.search_for(search, cx));
                            this.set_section(Section::History, cx);
                        }
                    }
                    ChangesEvent::EditRemainingSteps(model) => {
                        this.rebase_request = Some((
                            model.clone(),
                            crate::history::EditCommits {
                                base: None,
                                preset: Vec::new(),
                                test: false,
                                paused: true,
                            },
                        ));
                        cx.notify();
                    }
                    ChangesEvent::Stash(paths) => {
                        let _ = stash_target.update(cx, |refs, cx| {
                            refs.show_stash_files(paths.clone(), cx);
                        });
                    }
                },
            );
            let activity = cx.new(|cx| ActivityPanel::new(model.clone(), cx));
            let history = cx.new(|cx| {
                let mut history = HistoryView::new(model.clone(), refs.clone(), cx);
                history.set_hosted_env(self.hosted_env(), cx);
                history.set_commit_pulls(commit_pulls.clone(), cx);
                history
            });
            let diff_target = diff.downgrade();
            let history_model = model.clone();
            let history_events =
                cx.subscribe(&history, move |this, _, event: &HistoryEvent, cx| {
                    let selected = match event {
                        HistoryEvent::Selected(selected) => selected,
                        HistoryEvent::EditCommits(request) => {
                            this.rebase_request = Some((history_model.clone(), request.clone()));
                            cx.notify();
                            return;
                        }
                        HistoryEvent::BrowseFiles(oid) => {
                            this.browse_files(oid, cx);
                            return;
                        }
                        HistoryEvent::Compare(base, head) => {
                            this.compare(base.short().to_owned(), head.short().to_owned(), cx);
                            return;
                        }
                        HistoryEvent::ShowChanges => {
                            this.set_section(Section::Changes, cx);
                            return;
                        }
                        HistoryEvent::ShowPullRequest(number) => {
                            this.show_branch_pull(*number, cx);
                            return;
                        }
                        HistoryEvent::SavePatchSeries(commits) => {
                            this.sheet_request = Some(SheetRequest::PatchSeries(commits.clone()));
                            cx.notify();
                            return;
                        }
                        HistoryEvent::ShowDiff(target, title) => {
                            this.section = Section::Changes;
                            let _ = diff_target.update(cx, |diff, cx| {
                                diff.show(Some(target.clone()), title.clone(), cx);
                            });
                            cx.notify();
                            return;
                        }
                        HistoryEvent::Bisect(oid, verdict, goal, scope) => {
                            if let Some(tab) = this.tabs.iter().find(|t| t.model == history_model) {
                                tab.bisect.update(cx, |bar, cx| {
                                    bar.mark_commit(
                                        oid.clone(),
                                        *verdict,
                                        *goal,
                                        scope.clone(),
                                        cx,
                                    );
                                });
                            }
                            return;
                        }
                    };
                    if this.section == Section::History {
                        let (target, title) = selected
                            .clone()
                            .map_or((None, SharedString::default()), |(oid, summary)| {
                                (Some(DiffTarget::Commit(oid)), summary)
                            });
                        let _ = diff_target.update(cx, |diff, cx| diff.show(target, title, cx));
                    }
                });
            let diff_target = diff.downgrade();
            let refs_events =
                cx.subscribe(&refs, move |this, refs_entity, event: &RefsEvent, cx| {
                    match event {
                        RefsEvent::ShowDiff(target, title) => {
                            this.section = Section::Changes;
                            let _ = diff_target.update(cx, |diff, cx| {
                                diff.show(Some(target.clone()), title.clone(), cx);
                            });
                        }
                        RefsEvent::ShowInHistory(oid) => {
                            if let Some(history) = this
                                .tabs
                                .iter()
                                .find(|tab| tab.refs == refs_entity)
                                .map(|tab| tab.history.clone())
                            {
                                history.update(cx, |history, cx| history.reveal(oid, cx));
                                this.set_section(Section::History, cx);
                            }
                        }
                        RefsEvent::Compare { base, head } => {
                            this.compare(base.clone(), head.clone(), cx);
                        }
                        RefsEvent::ReviewSinceLastLook(remote_branch) => {
                            this.sheet_request =
                                Some(SheetRequest::SinceLastLook(remote_branch.clone()));
                            cx.notify();
                        }
                        RefsEvent::ShowReflog(target) => {
                            if let Some(reflog) = this
                                .tabs
                                .iter()
                                .find(|tab| tab.refs == refs_entity)
                                .map(|tab| tab.reflog.clone())
                            {
                                reflog.update(cx, |reflog, cx| reflog.show_ref(target.clone(), cx));
                                this.set_section(Section::Reflog, cx);
                            }
                        }
                        RefsEvent::OpenRepository(path) => {
                            if let Err(error) = this.open_path(path, true, cx) {
                                this.message = Some(error);
                            }
                        }
                        RefsEvent::CreateRelease(tag) => {
                            this.release_requested = Some(tag.clone());
                        }
                        RefsEvent::ShowPullRequest(number) => {
                            this.show_branch_pull(*number, cx);
                        }
                        RefsEvent::CreatePullRequest { branch, title } => {
                            this.create_pull_request_for = Some((branch.clone(), title.clone()));
                            this.sheet_request = Some(SheetRequest::CreatePull);
                        }
                        RefsEvent::CheckConnection(remote) => {
                            this.sheet_request =
                                Some(SheetRequest::Connection(Some(remote.clone())));
                        }
                        RefsEvent::RequestPull(branch) => {
                            if let Some(model) = this
                                .tabs
                                .iter()
                                .find(|tab| tab.refs == refs_entity)
                                .map(|tab| tab.model.clone())
                            {
                                this.request_pull(&model, branch.clone(), cx);
                            }
                        }
                    }
                    cx.notify();
                });
            let history_target = history.downgrade();
            let stash_refs = refs.downgrade();
            let diff_events = cx.subscribe(&diff, move |this, _, event: &DiffPaneEvent, cx| {
                match event {
                    DiffPaneEvent::ApplyStash { stash, drop } => {
                        let _ =
                            stash_refs.update(cx, |refs, cx| refs.apply_stash(stash, *drop, cx));
                        return;
                    }
                    DiffPaneEvent::ShowInHistory(oid) => {
                        let _ = history_target.update(cx, |history, cx| history.reveal(oid, cx));
                    }
                    DiffPaneEvent::SearchHistory(search) => {
                        let _ =
                            history_target.update(cx, |history, cx| history.search_for(search, cx));
                    }
                    DiffPaneEvent::ShowPullRequest(number) => {
                        this.show_branch_pull(*number, cx);
                        return;
                    }
                }
                this.set_section(Section::History, cx);
            });
            let files = cx.new(|cx| FilesView::new(model.clone(), cx));
            let files_history = history.downgrade();
            let files_diff = diff.downgrade();
            let files_refs = refs.downgrade();
            let files_events = cx.subscribe(&files, move |this, _, event: &FilesEvent, cx| {
                match event {
                    FilesEvent::Purge(path) => this.purge_requested = Some(path.clone()),
                    FilesEvent::Split(folder) => this.split_folder(folder.clone(), cx),
                    FilesEvent::Move(path) => {
                        let from = path.clone();
                        let _ = files_refs.update(cx, |refs, cx| {
                            refs.show(crate::refs::RefDialog::MovePath { from }, cx);
                        });
                    }
                    FilesEvent::History(path) => {
                        let search = crate::history::path_search(path);
                        let _ =
                            files_history.update(cx, |history, cx| history.search_for(&search, cx));
                        this.set_section(Section::History, cx);
                    }
                    FilesEvent::ShowDiff(target, title) => {
                        this.section = Section::Changes;
                        let _ = files_diff.update(cx, |diff, cx| {
                            diff.show(Some(target.clone()), title.clone(), cx);
                        });
                    }
                    FilesEvent::SearchHistory(search) => {
                        let _ =
                            files_history.update(cx, |history, cx| history.search_for(search, cx));
                        this.set_section(Section::History, cx);
                    }
                    FilesEvent::ShowCommit(oid) => {
                        let _ = files_history.update(cx, |history, cx| history.reveal(oid, cx));
                        this.set_section(Section::History, cx);
                    }
                }
                cx.notify();
            });
            let reflog = cx.new(|cx| ReflogView::new(model.clone(), refs.clone(), cx));
            let reflog_diff = diff.downgrade();
            let reflog_history = history.downgrade();
            let reflog_events =
                cx.subscribe(
                    &reflog,
                    move |this, _, event: &ReflogEvent, cx| match event {
                        ReflogEvent::Selected(selected) => {
                            if this.section == Section::Reflog {
                                let (target, title) = selected
                                    .clone()
                                    .map_or((None, SharedString::default()), |(oid, summary)| {
                                        (Some(DiffTarget::Commit(oid)), summary)
                                    });
                                let _ = reflog_diff.update(cx, |diff, cx| {
                                    diff.show_with(
                                        target,
                                        title,
                                        Some(crate::diff_pane::NOTHING_IN_REFLOG),
                                        cx,
                                    );
                                });
                            }
                        }
                        ReflogEvent::ShowInHistory(oid) => {
                            let _ =
                                reflog_history.update(cx, |history, cx| history.reveal(oid, cx));
                            this.set_section(Section::History, cx);
                        }
                    },
                );
            let insights = cx.new(|cx| InsightsView::new(model.clone(), cx));
            let insights_history = history.downgrade();
            let insights_events = cx.subscribe(
                &insights,
                move |this, _, event: &InsightsEvent, cx| match event {
                    InsightsEvent::Search(text) => {
                        let _ =
                            insights_history.update(cx, |history, cx| history.search_for(text, cx));
                        this.set_section(Section::History, cx);
                    }
                },
            );
            let compare = cx.new(|cx| CompareView::new(model.clone(), refs.clone(), cx));
            let compare_diff = diff.downgrade();
            let compare_history = history.downgrade();
            let compare_events = cx.subscribe(
                &compare,
                move |this, _, event: &CompareEvent, cx| match event {
                    CompareEvent::Selected(selected) => {
                        if this.section == Section::Compare {
                            let (target, title) = selected
                                .clone()
                                .map_or((None, SharedString::default()), |(target, title)| {
                                    (Some(target), title)
                                });
                            let _ =
                                compare_diff.update(cx, |diff, cx| diff.show(target, title, cx));
                        }
                    }
                    CompareEvent::ShowInHistory(oid) => {
                        let _ = compare_history.update(cx, |history, cx| history.reveal(oid, cx));
                        this.set_section(Section::History, cx);
                    }
                },
            );
            let bisect_history = history.downgrade();
            let bisect_model = model.entity_id();
            let bisect_events =
                cx.subscribe(
                    &bisect,
                    move |this, _, event: &BisectEvent, cx| match event {
                        BisectEvent::ShowCommit(oid) => {
                            let _ =
                                bisect_history.update(cx, |history, cx| history.reveal(oid, cx));
                            this.set_section(Section::History, cx);
                        }
                        BisectEvent::OpenAfter(name, path) => {
                            this.open_after
                                .push((bisect_model, name.clone(), path.clone()));
                        }
                        BisectEvent::RemoveWorktree { home, path } => {
                            this.remove_bisect_worktree(home.clone(), path.clone(), cx);
                        }
                    },
                );
            self.tabs.push(RepositoryTab {
                id: self.next_tab_id,
                title,
                model,
                changes,
                diff,
                branch_pull,
                refs,
                sync,
                bisect,
                activity,
                history,
                files,
                reflog,
                insights,
                compare,
                conflict,
                commit_pulls,
                pulls: None,
                issues: None,
                runs: None,
                releases: None,
                inbox,
                _inbox_events: inbox_events,
                _changes_events: changes_events,
                _conflict_notes: conflict_notes,
                _history_events: history_events,
                _refs_events: refs_events,
                _diff_events: diff_events,
                _files_events: files_events,
                _reflog_events: reflog_events,
                _insights_events: insights_events,
                _compare_events: compare_events,
                _bisect_events: bisect_events,
                _events: events,
            });
            self.next_tab_id += 1;
            self.active = self.tabs.len() - 1;
        }
        self.welcome = false;
        if save {
            let root = self.tabs[self.active]
                .model
                .read(cx)
                .repository()
                .root()
                .to_path_buf();
            self.session.remember(&root);
            self.sync_session_tabs(cx);
        }
        cx.notify();
        Ok(())
    }

    #[must_use]
    pub fn tab_titles(&self) -> Vec<SharedString> {
        self.tabs.iter().map(|tab| tab.title.clone()).collect()
    }

    #[must_use]
    pub fn active_index(&self) -> usize {
        self.active
    }

    #[must_use]
    pub fn section(&self) -> Section {
        self.section
    }

    #[must_use]
    pub fn session(&self) -> &Session {
        &self.session
    }

    fn active_model(&self) -> Option<&Entity<RepositoryModel>> {
        self.tabs.get(self.active).map(|tab| &tab.model)
    }

    fn save_session(&mut self) {
        self.session.active_tab = self.active;
        // Paths are read when saving so the session follows the tabs exactly.
        if let Some(path) = &self.session_path
            && let Err(error) = self.session.save(path)
        {
            self.message = Some(format!("Bonsai could not save its window layout: {error}").into());
        }
    }

    fn sync_session_tabs(&mut self, cx: &Context<Self>) {
        self.session.tabs = self
            .tabs
            .iter()
            .map(|tab| tab.model.read(cx).repository().root().to_path_buf())
            .collect();
        self.save_session();
    }

    fn select_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tabs.len() && (index != self.active || self.welcome) {
            self.active = index;
            self.welcome = false;
            self.save_session();
            cx.notify();
        }
    }

    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.sync_session_tabs(cx);
        cx.notify();
    }

    /// Moves the tab at `from` to `to`, keeping the same tab selected.
    pub fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let active = self.tabs.get(self.active).map(|tab| tab.id);
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(index) = active.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.active = index;
        }
        self.sync_session_tabs(cx);
        cx.notify();
    }

    /// Closes every tab but the one at `index`, or only those after it
    /// when `right_only`.
    pub fn close_tabs_except(&mut self, index: usize, right_only: bool, cx: &mut Context<Self>) {
        let Some(keep) = self.tabs.get(index).map(|tab| tab.id) else {
            return;
        };
        let active = self.tabs.get(self.active).map(|tab| tab.id);
        let mut position = 0;
        self.tabs.retain(|tab| {
            let stays = tab.id == keep || (right_only && position < index);
            position += 1;
            stays
        });
        self.active = active
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
            .unwrap_or_else(|| self.tabs.iter().position(|t| t.id == keep).unwrap_or(0));
        self.sync_session_tabs(cx);
        cx.notify();
    }

    /// What a right-click on the tab at `index` offers.
    fn tab_menu_items(&self, index: usize, cx: &Context<Self>) -> Vec<MenuItem> {
        let Some(root) = self
            .tabs
            .get(index)
            .map(|tab| tab.model.read(cx).repository().root().to_path_buf())
        else {
            return Vec::new();
        };
        let this = cx.entity().downgrade();
        let count = self.tabs.len();
        let act = |f: fn(&mut Self, usize, &mut Context<Self>)| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let _ = this.update(cx, |this, cx| f(this, index, cx));
            }
        };
        let pinned = self.session.pinned.contains(&root);
        let (reveal, copy, pin) = (root.clone(), root.clone(), root);
        vec![
            MenuItem::new("tab.close", "Close Tab")
                .icon(LucideIcon::X)
                .on_click(act(Self::close_tab)),
            MenuItem::new("tab.close-others", "Close Other Tabs")
                .icon(LucideIcon::CopyX)
                .disabled(count < 2)
                .on_click(act(|this, index, cx| {
                    this.close_tabs_except(index, false, cx);
                })),
            MenuItem::new("tab.close-right", "Close Tabs to the Right")
                .icon(LucideIcon::ArrowRightToLine)
                .disabled(index + 1 >= count)
                .on_click(act(|this, index, cx| {
                    this.close_tabs_except(index, true, cx);
                })),
            MenuItem::separator(),
            MenuItem::new("tab.move-left", "Move Left")
                .icon(LucideIcon::ArrowLeft)
                .disabled(index == 0)
                .on_click(act(|this, index, cx| this.move_tab(index, index - 1, cx))),
            MenuItem::new("tab.move-right", "Move Right")
                .icon(LucideIcon::ArrowRight)
                .disabled(index + 1 >= count)
                .on_click(act(|this, index, cx| this.move_tab(index, index + 1, cx))),
            MenuItem::separator(),
            MenuItem::new(
                "tab.pin",
                if pinned {
                    "Unpin from Welcome"
                } else {
                    "Pin to Welcome"
                },
            )
            .icon(if pinned {
                LucideIcon::PinOff
            } else {
                LucideIcon::Pin
            })
            .on_click({
                let this = this.clone();
                move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle_pin(&pin, cx));
                }
            }),
            MenuItem::new("tab.reveal", "Show in Finder")
                .icon(LucideIcon::FolderOpen)
                .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            MenuItem::new("tab.copy-path", "Copy Path")
                .icon(LucideIcon::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                        copy.display().to_string(),
                    ));
                }),
        ]
    }

    fn prompt_open(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Open".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.open_paths(&paths, cx);
            });
        })
        .detach();
    }

    /// Opens each path in a tab and remembers it, reporting the first failure.
    pub fn open_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for path in paths {
            if let Err(error) = self.open_path(path, true, cx) {
                self.message = Some(error);
            }
        }
        cx.notify();
    }

    /// Opens a recent repository, or explains that it moved.
    fn open_recent(&mut self, path: &Path, cx: &mut Context<Self>) {
        if path.exists() {
            if let Err(error) = self.open_path(path, true, cx) {
                self.message = Some(error);
            }
        } else {
            self.message = Some(
                format!(
                    "{} no longer exists. Remove it from Recent, or open it from its new location.",
                    path.display()
                )
                .into(),
            );
        }
        cx.notify();
    }

    fn on_open_recent(
        &mut self,
        action: &commands::OpenRecent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.welcome = false;
        self.open_recent(&action.0, cx);
    }

    fn on_clear_recents(
        &mut self,
        _: &commands::ClearRecents,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.recents.clear();
        self.save_session();
        cx.notify();
    }

    /// Pins a repository to the top of the Welcome screen, or unpins it.
    fn toggle_pin(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.session.toggle_pin(path);
        self.save_session();
        cx.notify();
    }

    fn forget_recent(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.session.forget(path);
        self.save_session();
        cx.notify();
    }

    /// Opens the New Repository dialog.
    pub fn show_new_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(git) = self.git.clone() else { return };
        let parent = self
            .session
            .clone_parent
            .clone()
            .filter(|p| p.is_dir())
            .or_else(home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let dialog = cx.new(|cx| NewRepoDialog::new(git, parent, window, cx));
        self.new_repo_events = Some(cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &NewRepoEvent, window, cx| match event {
                NewRepoEvent::Created { path, commit } => {
                    this.new_repo_handle.close(window, cx);
                    this.new_repo = None;
                    if let Err(error) = this.open_path(path, true, cx) {
                        this.message = Some(error);
                    } else if *commit && let Some(model) = this.active_model().cloned() {
                        model.update(cx, |model, cx| {
                            model.run(
                                "Initial commit",
                                |repository| repository.commit("Initial commit", false).map(|_| ()),
                                cx,
                            );
                        });
                    }
                    cx.notify();
                }
                NewRepoEvent::ParentChanged(parent) => {
                    this.session.clone_parent = Some(parent.clone());
                    this.save_session();
                }
                NewRepoEvent::Dismissed => {
                    this.new_repo_handle.close(window, cx);
                    this.new_repo = None;
                    cx.notify();
                }
            },
        ));
        self.new_repo_handle.open(window, cx);
        // The dialog takes focus as it first draws; the name field gets it
        // after that.
        let target = dialog.downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = target.update(cx, |dialog, cx| dialog.focus(window, cx));
        });
        self.new_repo = Some(dialog);
        cx.notify();
    }

    /// Opens the Clone dialog, optionally filled with `url`.
    /// Opens Purge from History for the active repository.
    pub fn show_purge(
        &mut self,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().cloned().filter(|_| !self.welcome) else {
            return;
        };
        let backups = backup_dir(self.session_path.as_deref());
        let sheet = cx.new(|cx| PurgeSheet::new(model, backups, path, window, cx));
        self.purge_events = Some(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &PurgeEvent, window, cx| match event {
                PurgeEvent::Dismissed => {
                    this.purge_handle.close(window, cx);
                    this.purge = None;
                    cx.notify();
                }
            },
        ));
        self.purge = Some(sheet);
        self.purge_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Edit Commits (an interactive rebase) for `model`.
    pub fn show_rebase(
        &mut self,
        model: Entity<RepositoryModel>,
        request: EditCommits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sheet = cx.new(|cx| {
            if request.paused {
                RebaseSheet::paused(model, window, cx)
            } else {
                RebaseSheet::new(model, request.base, request.preset, window, cx)
            }
        });
        if request.test {
            sheet.update(cx, |sheet, _| sheet.focus_run());
        }
        self.rebase_events = Some(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &RebaseEvent, window, cx| match event {
                RebaseEvent::Dismissed => {
                    this.rebase_handle.close(window, cx);
                    this.rebase = None;
                    cx.notify();
                }
            },
        ));
        self.rebase = Some(sheet);
        self.rebase_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn rebase_sheet(&self) -> Option<&Entity<RebaseSheet>> {
        self.rebase.as_ref()
    }

    fn render_rebase(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.rebase.popup", "Edit Commits", cx)
            .max_w(px(760.))
            .when_some(self.rebase.clone(), gpui_kit::ParentElement::child);
        dialog("workspace.rebase", &self.rebase_handle, popup, window, cx)
            .on_cancel(move |_, _, _| true)
    }

    /// Opens Fix Authors in History for the active repository.
    pub fn show_fix_authors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().cloned().filter(|_| !self.welcome) else {
            return;
        };
        let backups = backup_dir(self.session_path.as_deref());
        let sheet = cx.new(|cx| AuthorsSheet::new(model, backups, window, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &AuthorsEvent, window, cx| match event {
                AuthorsEvent::Dismissed => {
                    this.authors_handle.close(window, cx);
                    this.authors = None;
                    cx.notify();
                }
            },
        );
        self.authors = Some((sheet, events));
        self.authors_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Move Files into Git LFS for the active repository.
    pub fn show_move_into_lfs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().cloned().filter(|_| !self.welcome) else {
            return;
        };
        let backups = backup_dir(self.session_path.as_deref());
        let sheet = cx.new(|cx| LfsSheet::new(model, backups, window, cx));
        let events =
            cx.subscribe_in(
                &sheet,
                window,
                |this, _, event: &LfsEvent, window, cx| match event {
                    LfsEvent::Dismissed => {
                        this.lfs_handle.close(window, cx);
                        this.lfs = None;
                        cx.notify();
                    }
                },
            );
        self.lfs = Some((sheet, events));
        self.lfs_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn lfs_sheet(&self) -> Option<&Entity<LfsSheet>> {
        self.lfs.as_ref().map(|(sheet, _)| sheet)
    }

    fn on_move_into_lfs(
        &mut self,
        _: &commands::MoveIntoLfs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_move_into_lfs(window, cx);
    }

    #[must_use]
    pub fn authors_sheet(&self) -> Option<&Entity<AuthorsSheet>> {
        self.authors.as_ref().map(|(sheet, _)| sheet)
    }

    fn on_fix_authors(
        &mut self,
        _: &commands::FixAuthors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_fix_authors(window, cx);
    }

    #[must_use]
    pub fn purge_sheet(&self) -> Option<&Entity<PurgeSheet>> {
        self.purge.as_ref()
    }

    fn on_purge(
        &mut self,
        _: &commands::PurgeFromHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_purge(None, window, cx);
    }

    /// Removes a worktree Bonsai made to bisect in, through the worktree
    /// it came from, then closes its tab and shows that one. One with work
    /// of its own stays open, and says what.
    fn remove_bisect_worktree(&mut self, home: PathBuf, path: PathBuf, cx: &mut Context<Self>) {
        let git = match self.git.clone() {
            Ok(git) => git,
            Err(error) => {
                self.message = Some(error);
                cx.notify();
                return;
            }
        };
        let removing = (home.clone(), path.clone());
        let task = cx.background_spawn(async move {
            Repository::discover(&git, &home)
                .and_then(|repository| repository.remove_bisect_worktree(&path))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let (home, path) = removing;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.message = Some(
                        format!(
                            "Couldn't remove the bisect worktree at {}. {error}",
                            path.display()
                        )
                        .into(),
                    );
                    if let Some(tab) = this
                        .tabs
                        .iter()
                        .find(|tab| tab.model.read(cx).repository().root() == path)
                    {
                        tab.bisect.update(cx, BisectBar::removal_failed);
                    }
                    cx.notify();
                    return;
                }
                if let Some(index) = this
                    .tabs
                    .iter()
                    .position(|tab| tab.model.read(cx).repository().root() == path)
                {
                    this.close_tab(index, cx);
                }
                this.forget_recent(&path, cx);
                if let Err(error) = this.open_path(&home, true, cx) {
                    this.message = Some(error);
                }
                this.toasts.update(cx, |toasts, cx| {
                    toasts.push(
                        "workspace.bisect-worktree",
                        Notice::new("Removed the bisect worktree")
                            .timeout(std::time::Duration::from_secs(6)),
                        cx,
                    );
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Marks the commit checked out as bad and opens History to pick a
    /// good one.
    fn on_start_bisect(
        &mut self,
        _: &commands::StartBisect,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) else {
            return;
        };
        let head = tab.model.read(cx).snapshot().and_then(|s| match &s.head {
            bonsai_git::Head::Branch { oid, .. } => oid.clone(),
            bonsai_git::Head::Detached { oid } => Some(oid.clone()),
        });
        let Some(head) = head else { return };
        let bisecting = tab.bisect.read(cx).state().is_some();
        // The good mark comes from History, so the bisect looks at what
        // History shows.
        let scope = tab.history.read(cx).bisect_scope();
        if !bisecting {
            tab.bisect.update(cx, |bar, cx| {
                bar.mark_commit(
                    head,
                    bonsai_git::BisectVerdict::Bad,
                    bonsai_git::BisectGoal::Bug,
                    scope,
                    cx,
                );
            });
        }
        self.set_section(Section::History, cx);
    }

    /// Opens Sync Tags for the current branch's remote, else origin, else
    /// the first remote.
    fn on_sync_tags(&mut self, _: &commands::SyncTags, _: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) else {
            return;
        };
        let Some(snapshot) = tab.model.read(cx).snapshot() else {
            return;
        };
        let upstream = match &snapshot.head {
            bonsai_git::Head::Branch { name, .. } => snapshot
                .branches
                .iter()
                .find(|b| b.name == *name)
                .and_then(|b| b.upstream.as_ref())
                .and_then(|u| {
                    // Remote names may hold slashes: take the longest that
                    // prefixes the upstream.
                    snapshot
                        .remotes
                        .iter()
                        .filter(|r| u.name.starts_with(&format!("{}/", r.name)))
                        .max_by_key(|r| r.name.len())
                        .map(|r| r.name.clone())
                }),
            bonsai_git::Head::Detached { .. } => None,
        };
        let remote = upstream
            .filter(|remote| snapshot.remotes.iter().any(|r| r.name == *remote))
            .or_else(|| {
                snapshot
                    .remotes
                    .iter()
                    .find(|r| r.name == "origin")
                    .or_else(|| snapshot.remotes.first())
                    .map(|r| r.name.clone())
            });
        let Some(remote) = remote else {
            self.message = Some("This repository has no remote to sync tags with.".into());
            cx.notify();
            return;
        };
        tab.refs
            .update(cx, |refs, cx| refs.show(RefDialog::SyncTags { remote }, cx));
    }

    fn on_subtrees(&mut self, _: &commands::Subtrees, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) {
            tab.refs
                .update(cx, |refs, cx| refs.show(RefDialog::Subtrees, cx));
        }
    }

    fn on_add_submodule(
        &mut self,
        _: &commands::AddSubmodule,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) {
            tab.refs
                .update(cx, |refs, cx| refs.show(RefDialog::AddSubmodule, cx));
        }
    }

    fn on_scan_history(
        &mut self,
        _: &commands::ScanHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_purge(None, window, cx);
        if let Some(sheet) = &self.purge {
            sheet.update(cx, |sheet, cx| sheet.show_suggested(true, cx));
        }
    }

    /// Tells Open on GitHub and the like which provider each signed-in
    /// account's host is.
    fn load_account_hosts(&self, cx: &mut Context<Self>) {
        let hosts = crate::accounts::account_hosts(&self.accounts_path());
        cx.set_global(crate::web::AccountHosts(hosts));
    }

    /// Where the accounts list is kept: beside the session file.
    fn accounts_path(&self) -> PathBuf {
        let dir = self
            .session_path
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(crate::session::data_dir, Path::to_path_buf);
        crate::accounts::accounts_path(&dir)
    }

    /// Opens the Accounts sheet with the Keychain and the system's HTTP.
    pub fn show_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = Accounts::load(
            self.accounts_path(),
            std::sync::Arc::from(bonsai_keychain::default_store()),
        );
        let client = crate::http::default_client();
        self.show_accounts_with(accounts, client, window, cx);
    }

    pub fn show_accounts_with(
        &mut self,
        accounts: Accounts,
        client: std::sync::Arc<dyn bonsai_providers::HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sheet = cx.new(|cx| AccountsSheet::new(accounts, client, window, cx));
        self.accounts_events = Some(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &AccountsEvent, window, cx| match event {
                AccountsEvent::Dismissed => {
                    this.load_account_hosts(cx);
                    // An account just added shows at once, not once the
                    // list read for the sign-in page is a while old.
                    this.connected.take();
                    // A repository that wasn't found may be private, and
                    // visible to an account just added or signed in again.
                    if let Some(clone) = &this.clone {
                        clone.update(cx, |clone, cx| clone.recheck_not_found(window, cx));
                    }
                    this.accounts_handle.close(window, cx);
                    this.accounts = None;
                    this.remote_browser = None;
                    // Every screen that shows reads again, as after a
                    // sign-in that expired: CI Runs, Releases, the Inbox,
                    // pull requests and issues.
                    if this.hosted_showing(cx).is_some() {
                        this.show_hosted_section(cx);
                    }
                    // Accounts may have changed: the Inbox reads its list
                    // again as it next shows.
                    for tab in &this.tabs {
                        tab.inbox.update(cx, |inbox, _| inbox.forget_read());
                    }
                    cx.notify();
                }
            },
        ));
        self.accounts = Some(sheet);
        self.accounts_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn accounts_sheet(&self) -> Option<&Entity<AccountsSheet>> {
        self.accounts.as_ref()
    }

    pub fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = cx.new(|cx| SettingsSheet::new(window, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &SettingsEvent, window, cx| match event {
                SettingsEvent::Dismissed => {
                    this.settings_handle.close(window, cx);
                    this.settings = None;
                    cx.notify();
                }
            },
        );
        self.settings = Some((sheet, events));
        self.settings_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Git Settings: every setting Git reads for the active
    /// repository.
    pub fn show_git_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let sheet = cx.new(|cx| GitSettingsSheet::new(model, window, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &GitSettingsEvent, window, cx| match event {
                GitSettingsEvent::Dismissed => {
                    this.git_settings_handle.close(window, cx);
                    this.git_settings = None;
                    cx.notify();
                }
            },
        );
        self.git_settings = Some((sheet, events));
        self.git_settings_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Save as Patch Series for `commits` of the active repository.
    pub fn show_series(
        &mut self,
        commits: Vec<bonsai_git::Oid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let sheet = cx.new(|cx| SeriesSheet::new(model, commits, window, cx));
        let events = cx.subscribe_in(&sheet, window, |this, _, _: &SeriesEvent, window, cx| {
            this.series_handle.close(window, cx);
            this.series = None;
            cx.notify();
        });
        self.series = Some((sheet, events));
        self.series_handle.open(window, cx);
        cx.notify();
    }

    fn render_series(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.series.popup", "Save as Patch Series", cx)
            .max_w(px(620.))
            .when_some(
                self.series.as_ref().map(|(sheet, _)| sheet.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog("workspace.series", &self.series_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.series = None;
                    cx.notify();
                });
                true
            },
        )
    }

    /// Opens Check Connection for `remote` (or the usual one) of the active
    /// repository.
    pub fn show_connection(
        &mut self,
        remote: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let sheet = cx.new(|cx| ConnectionSheet::new(model, remote, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &ConnectionEvent, window, cx| {
                this.connection_handle.close(window, cx);
                this.connection = None;
                if matches!(event, ConnectionEvent::ShowGitSettings) {
                    this.show_git_settings(window, cx);
                }
                cx.notify();
            },
        );
        self.connection = Some((sheet, events));
        self.connection_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Repository Settings for the active repository.
    pub fn show_repo_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let sheet = cx.new(|cx| RepoSettingsSheet::new(model, window, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &RepoSettingsEvent, window, cx| match event {
                RepoSettingsEvent::Dismissed => {
                    this.repo_settings_handle.close(window, cx);
                    this.repo_settings = None;
                    cx.notify();
                }
                RepoSettingsEvent::ShowAll => {
                    this.repo_settings_handle.close(window, cx);
                    this.repo_settings = None;
                    this.show_git_settings(window, cx);
                }
            },
        );
        self.repo_settings = Some((sheet, events));
        self.repo_settings_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Clean Up Branches for the active repository.
    pub fn show_clean_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| CleanUpDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &CleanUpEvent, window, cx| match event {
                CleanUpEvent::Done => {
                    this.clean_up_handle.close(window, cx);
                    this.clean_up = None;
                    cx.notify();
                }
            },
        );
        self.clean_up = Some((dialog, events));
        self.clean_up_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Optimize Repository for the active repository.
    pub fn show_optimize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| OptimizeDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &OptimizeEvent, window, cx| match event {
                OptimizeEvent::Done => {
                    this.optimize_handle.close(window, cx);
                    this.optimize = None;
                    cx.notify();
                }
            },
        );
        self.optimize = Some((dialog, events));
        self.optimize_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Check for Damage for the active repository, which starts
    /// checking right away.
    pub fn show_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| CheckDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &CheckEvent, window, cx| match event {
                CheckEvent::Done => {
                    this.check_handle.close(window, cx);
                    this.check = None;
                    cx.notify();
                }
            },
        );
        self.check = Some((dialog, events));
        self.check_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn check_dialog(&self) -> Option<&Entity<CheckDialog>> {
        self.check.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_check(
        &mut self,
        _: &commands::CheckRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_check(window, cx);
    }

    fn render_check(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.check.popup", "Check for Damage", cx)
            .max_w(px(520.))
            .when_some(
                self.check.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog("workspace.check", &self.check_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.check = None;
                    cx.notify();
                });
                true
            },
        )
    }

    /// Opens Git Flow for the active repository.
    pub fn show_git_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| GitFlowDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &GitFlowEvent, window, cx| match event {
                GitFlowEvent::Done => {
                    this.git_flow_handle.close(window, cx);
                    this.git_flow = None;
                    cx.notify();
                }
            },
        );
        self.git_flow = Some((dialog, events));
        self.git_flow_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn git_flow_dialog(&self) -> Option<&Entity<GitFlowDialog>> {
        self.git_flow.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_git_flow(&mut self, _: &commands::GitFlow, window: &mut Window, cx: &mut Context<Self>) {
        self.show_git_flow(window, cx);
    }

    fn render_git_flow(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.git-flow.popup", "Git Flow", cx)
            .max_w(px(500.))
            .when_some(
                self.git_flow.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.git-flow",
            &self.git_flow_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.git_flow = None;
                cx.notify();
            });
            true
        })
    }

    #[must_use]
    pub fn optimize_dialog(&self) -> Option<&Entity<OptimizeDialog>> {
        self.optimize.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_optimize(
        &mut self,
        _: &commands::OptimizeRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_optimize(window, cx);
    }

    fn render_optimize(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.optimize.popup", "Optimize Repository", cx)
            .max_w(px(460.))
            .when_some(
                self.optimize.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.optimize",
            &self.optimize_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.optimize = None;
                cx.notify();
            });
            true
        })
    }

    #[must_use]
    pub fn clean_up_dialog(&self) -> Option<&Entity<CleanUpDialog>> {
        self.clean_up.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_clean_up(
        &mut self,
        _: &commands::CleanUpBranches,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_clean_up(window, cx);
    }

    fn render_clean_up(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.clean-up.popup", "Clean Up Branches", cx)
            .max_w(px(480.))
            .when_some(
                self.clean_up.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.clean-up",
            &self.clean_up_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.clean_up = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Remove Ignored Files for the active repository.
    pub fn show_remove_ignored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| RemoveIgnoredDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &RemoveIgnoredEvent, window, cx| match event {
                RemoveIgnoredEvent::Done => {
                    this.remove_ignored_handle.close(window, cx);
                    this.remove_ignored = None;
                    cx.notify();
                }
            },
        );
        self.remove_ignored = Some((dialog, events));
        self.remove_ignored_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn remove_ignored_dialog(&self) -> Option<&Entity<RemoveIgnoredDialog>> {
        self.remove_ignored.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_remove_ignored(
        &mut self,
        _: &commands::RemoveIgnoredFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_remove_ignored(window, cx);
    }

    fn render_remove_ignored(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.remove-ignored.popup", "Remove Ignored Files", cx)
            .max_w(px(520.))
            .when_some(
                self.remove_ignored
                    .as_ref()
                    .map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.remove-ignored",
            &self.remove_ignored_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.remove_ignored = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Restore Deleted Files for the active repository.
    pub fn show_restore_deleted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| RestoreDeletedDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &RestoreDeletedEvent, window, cx| match event {
                RestoreDeletedEvent::Done => {
                    this.restore_deleted_handle.close(window, cx);
                    this.restore_deleted = None;
                    cx.notify();
                }
            },
        );
        self.restore_deleted = Some((dialog, events));
        self.restore_deleted_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn restore_deleted_dialog(&self) -> Option<&Entity<RestoreDeletedDialog>> {
        self.restore_deleted.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_restore_deleted(
        &mut self,
        _: &commands::RestoreDeletedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_restore_deleted(window, cx);
    }

    fn render_restore_deleted(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup(
            "workspace.restore-deleted.popup",
            "Restore Deleted Files",
            cx,
        )
        .max_w(px(560.))
        .when_some(
            self.restore_deleted
                .as_ref()
                .map(|(dialog, _)| dialog.clone()),
            gpui_kit::ParentElement::child,
        );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.restore-deleted",
            &self.restore_deleted_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.restore_deleted = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Local History for the active repository.
    pub fn show_local_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| LocalHistoryDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &LocalHistoryEvent, window, cx| match event {
                LocalHistoryEvent::Done => {
                    this.local_history_handle.close(window, cx);
                    this.local_history = None;
                    cx.notify();
                }
            },
        );
        self.local_history = Some((dialog, events));
        self.local_history_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn local_history_dialog(&self) -> Option<&Entity<LocalHistoryDialog>> {
        self.local_history.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_local_history(
        &mut self,
        _: &commands::LocalHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_local_history(window, cx);
    }

    fn render_local_history(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.local-history.popup", "Local History", cx)
            .max_w(px(780.))
            .when_some(
                self.local_history
                    .as_ref()
                    .map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.local-history",
            &self.local_history_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.local_history = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Learn Resolutions from Past Merges for the active repository.
    pub fn show_learn_resolutions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| LearnResolutionsDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &LearnResolutionsEvent, window, cx| match event {
                LearnResolutionsEvent::Done => {
                    this.learn_resolutions_handle.close(window, cx);
                    this.learn_resolutions = None;
                    cx.notify();
                }
            },
        );
        self.learn_resolutions = Some((dialog, events));
        self.learn_resolutions_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn learn_resolutions_dialog(&self) -> Option<&Entity<LearnResolutionsDialog>> {
        self.learn_resolutions.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_learn_resolutions(
        &mut self,
        _: &commands::LearnResolutions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_learn_resolutions(window, cx);
    }

    fn render_learn_resolutions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup(
            "workspace.learn-resolutions.popup",
            "Learn Resolutions from Past Merges",
            cx,
        )
        .max_w(px(560.))
        .when_some(
            self.learn_resolutions
                .as_ref()
                .map(|(dialog, _)| dialog.clone()),
            gpui_kit::ParentElement::child,
        );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.learn-resolutions",
            &self.learn_resolutions_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.learn_resolutions = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Conflict Forecast for the active repository.
    pub fn show_conflict_forecast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| ConflictForecastDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &ConflictForecastEvent, window, cx| match event {
                ConflictForecastEvent::Done => {
                    this.conflict_forecast_handle.close(window, cx);
                    this.conflict_forecast = None;
                    cx.notify();
                }
                ConflictForecastEvent::Compare { base, head } => {
                    this.conflict_forecast_handle.close(window, cx);
                    this.conflict_forecast = None;
                    this.compare(base.clone(), head.clone(), cx);
                }
            },
        );
        self.conflict_forecast = Some((dialog, events));
        self.conflict_forecast_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn conflict_forecast_dialog(&self) -> Option<&Entity<ConflictForecastDialog>> {
        self.conflict_forecast.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_conflict_forecast(
        &mut self,
        _: &commands::ConflictForecast,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_conflict_forecast(window, cx);
    }

    fn render_conflict_forecast(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.conflict-forecast.popup", "Conflict Forecast", cx)
            .max_w(px(640.))
            .when_some(
                self.conflict_forecast
                    .as_ref()
                    .map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.conflict-forecast",
            &self.conflict_forecast_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.conflict_forecast = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Export Rules for the active repository.
    pub fn show_export_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| ExportRulesDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &ExportRulesEvent, window, cx| match event {
                ExportRulesEvent::Done => {
                    this.export_rules_handle.close(window, cx);
                    this.export_rules = None;
                    cx.notify();
                }
            },
        );
        self.export_rules = Some((dialog, events));
        self.export_rules_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn export_rules_dialog(&self) -> Option<&Entity<ExportRulesDialog>> {
        self.export_rules.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_export_rules(
        &mut self,
        _: &commands::ExportRules,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_export_rules(window, cx);
    }

    fn render_export_rules(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.export-rules.popup", "Export Rules", cx)
            .max_w(px(640.))
            .when_some(
                self.export_rules.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.export-rules",
            &self.export_rules_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.export_rules = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Get Ready to Work Offline for the active repository.
    pub fn show_offline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| OfflineDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &OfflineEvent, window, cx| match event {
                OfflineEvent::Done => {
                    this.offline_handle.close(window, cx);
                    this.offline = None;
                    cx.notify();
                }
            },
        );
        self.offline = Some((dialog, events));
        self.offline_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn offline_dialog(&self) -> Option<&Entity<OfflineDialog>> {
        self.offline.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_prepare_offline(
        &mut self,
        _: &commands::PrepareOffline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_offline(window, cx);
    }

    fn render_offline(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.offline.popup", "Get Ready to Work Offline", cx)
            .max_w(px(600.))
            .when_some(
                self.offline.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog("workspace.offline", &self.offline_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.offline = None;
                    cx.notify();
                });
                true
            },
        )
    }

    /// Opens Test Every Commit for the active repository.
    pub fn show_test_commits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        // A run in progress stays: show it again rather than start over.
        if self
            .test_commits
            .as_ref()
            .is_some_and(|(dialog, _)| dialog.read(cx).model() == &model)
        {
            self.test_commits_handle.open(window, cx);
            cx.notify();
            return;
        }
        let dialog = cx.new(|cx| TestCommitsDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &TestCommitsEvent, window, cx| match event {
                TestCommitsEvent::Done => {
                    this.test_commits_handle.close(window, cx);
                    this.test_commits = None;
                    cx.notify();
                }
            },
        );
        self.test_commits = Some((dialog, events));
        self.test_commits_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn test_commits_dialog(&self) -> Option<&Entity<TestCommitsDialog>> {
        self.test_commits.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_test_commits(
        &mut self,
        _: &commands::TestCommits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_test_commits(window, cx);
    }

    fn render_test_commits(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.test-commits.popup", "Test Every Commit", cx)
            .max_w(px(680.))
            .when_some(
                self.test_commits.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.test-commits",
            &self.test_commits_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.test_commits = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Check Hooks for the active repository.
    pub fn show_hook_doctor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| HookDoctorDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &HookDoctorEvent, window, cx| match event {
                HookDoctorEvent::Done => {
                    this.hook_doctor_handle.close(window, cx);
                    this.hook_doctor = None;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }
            },
        );
        self.hook_doctor = Some((dialog, events));
        self.hook_doctor_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn hook_doctor_dialog(&self) -> Option<&Entity<HookDoctorDialog>> {
        self.hook_doctor.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_check_hooks(
        &mut self,
        _: &commands::CheckHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_hook_doctor(window, cx);
    }

    fn render_hook_doctor(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.hook-doctor.popup", "Check Hooks", cx)
            .max_w(px(620.))
            .when_some(
                self.hook_doctor.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.hook-doctor",
            &self.hook_doctor_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.hook_doctor = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Run Git Alias for alias `name` of the active repository.
    pub fn show_run_alias(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let Some(definition) = model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| snapshot.aliases.get(name).cloned())
        else {
            self.message = Some(format!("git {name} isn't one of your aliases any more.").into());
            cx.notify();
            return;
        };
        let name = name.to_owned();
        let dialog = cx.new(|cx| RunAliasDialog::new(model, name, definition, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &RunAliasEvent, window, cx| match event {
                RunAliasEvent::Done => {
                    this.run_alias_handle.close(window, cx);
                    this.run_alias = None;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }
            },
        );
        self.run_alias_handle.open(window, cx);
        // The dialog takes focus as it first draws; the arguments get it
        // after that.
        let target = dialog.downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = target.update(cx, |dialog, cx| dialog.focus(window, cx));
        });
        self.run_alias = Some((dialog, events));
        cx.notify();
    }

    #[must_use]
    pub fn run_alias_dialog(&self) -> Option<&Entity<RunAliasDialog>> {
        self.run_alias.as_ref().map(|(dialog, _)| dialog)
    }

    fn render_run_alias(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.run-alias.popup", "Run Git Alias", cx)
            .max_w(px(640.))
            .when_some(
                self.run_alias.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.run-alias",
            &self.run_alias_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.run_alias = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Find Duplicate Commits for the current branch.
    pub fn show_duplicates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| DuplicatesDialog::new(model, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &DuplicatesEvent, window, cx| match event {
                DuplicatesEvent::Done => {
                    this.duplicates_handle.close(window, cx);
                    this.duplicates = None;
                    cx.notify();
                }
            },
        );
        self.duplicates = Some((dialog, events));
        self.duplicates_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn duplicates_dialog(&self) -> Option<&Entity<DuplicatesDialog>> {
        self.duplicates.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_find_duplicates(
        &mut self,
        _: &commands::FindDuplicates,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_duplicates(window, cx);
    }

    fn render_duplicates(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.duplicates.popup", "Find Duplicate Commits", cx)
            .max_w(px(600.))
            .when_some(
                self.duplicates.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.duplicates",
            &self.duplicates_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.duplicates = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Readable Diffs for the active repository.
    pub fn show_readable_diffs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| ReadableDiffsDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &ReadableDiffsEvent, window, cx| match event {
                ReadableDiffsEvent::Done => {
                    this.readable_diffs_handle.close(window, cx);
                    this.readable_diffs = None;
                    cx.notify();
                }
            },
        );
        self.readable_diffs = Some((dialog, events));
        self.readable_diffs_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn readable_diffs_dialog(&self) -> Option<&Entity<ReadableDiffsDialog>> {
        self.readable_diffs.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_readable_diffs(
        &mut self,
        _: &commands::ReadableDiffs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_readable_diffs(window, cx);
    }

    fn render_readable_diffs(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.readable-diffs.popup", "Readable Diffs", cx)
            .max_w(px(640.))
            .when_some(
                self.readable_diffs
                    .as_ref()
                    .map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.readable-diffs",
            &self.readable_diffs_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.readable_diffs = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Recover Lost Files for the active repository.
    pub fn show_lost_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| LostFilesDialog::new(model, window, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &LostFilesEvent, window, cx| match event {
                LostFilesEvent::Done => {
                    this.lost_files_handle.close(window, cx);
                    this.lost_files = None;
                    cx.notify();
                }
            },
        );
        self.lost_files = Some((dialog, events));
        self.lost_files_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn lost_files_dialog(&self) -> Option<&Entity<LostFilesDialog>> {
        self.lost_files.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_lost_files(
        &mut self,
        _: &commands::RecoverLostFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_lost_files(window, cx);
    }

    fn render_lost_files(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.lost-files.popup", "Recover Lost Files", cx)
            .max_w(px(620.))
            .when_some(
                self.lost_files.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.lost-files",
            &self.lost_files_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.lost_files = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens What's Only on This Mac, over every open, pinned and recent
    /// repository.
    pub fn show_only_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(git) = self.git.clone() else {
            self.message = Some("Bonsai can't find Git, so it can't check repositories.".into());
            cx.notify();
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let paths: Vec<PathBuf> = self
            .tabs
            .iter()
            .map(|tab| tab.model.read(cx).repository().root().to_path_buf())
            .chain(self.session.pinned.iter().cloned())
            .chain(self.session.unpinned_recents().cloned())
            .filter(|path| seen.insert(canonical(path)))
            .collect();
        let dialog = cx.new(|cx| OnlyHereDialog::new(git, paths, cx));
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &OnlyHereEvent, window, cx| match event {
                OnlyHereEvent::Done => {
                    this.only_here_handle.close(window, cx);
                    this.only_here = None;
                    cx.notify();
                }
                // Stays open, so the rest can be opened too.
                OnlyHereEvent::Open(path) => {
                    this.open_paths(std::slice::from_ref(path), cx);
                    cx.notify();
                }
            },
        );
        self.only_here = Some((dialog, events));
        self.only_here_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn only_here_dialog(&self) -> Option<&Entity<OnlyHereDialog>> {
        self.only_here.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_only_here(
        &mut self,
        _: &commands::OnlyHere,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_only_here(window, cx);
    }

    fn render_only_here(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.only-here.popup", "What's Only on This Mac", cx)
            .max_w(px(620.))
            .when_some(
                self.only_here.as_ref().map(|(dialog, _)| dialog.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.only-here",
            &self.only_here_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.only_here = None;
                cx.notify();
            });
            true
        })
    }

    /// Opens Compare Branch Versions for the current branch.
    pub fn show_branch_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| BranchVersionsDialog::new(model, cx));
        self.open_branch_versions(dialog, window, cx);
    }

    /// Opens Review Since Last Look for a remote branch such as
    /// `origin/feature`; without one, for the current branch's upstream.
    pub fn show_since_last_look(
        &mut self,
        remote_branch: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let remote_branch = remote_branch.or_else(|| {
            let snapshot = model.read(cx).snapshot()?;
            let bonsai_git::Head::Branch { name, .. } = &snapshot.head else {
                return None;
            };
            snapshot
                .branches
                .iter()
                .find(|b| &b.name == name)?
                .upstream
                .as_ref()
                .filter(|u| !u.gone)
                // Not a local branch as upstream.
                .filter(|u| {
                    snapshot
                        .remote_branches
                        .iter()
                        .any(|r| format!("{}/{}", r.remote, r.name) == u.name)
                })
                .map(|u| u.name.clone())
        });
        let Some(remote_branch) = remote_branch else {
            self.message =
                Some("Review Since Last Look needs a branch that tracks a remote branch.".into());
            cx.notify();
            return;
        };
        let dialog = cx.new(|cx| BranchVersionsDialog::for_remote(model, remote_branch, cx));
        self.open_branch_versions(dialog, window, cx);
    }

    fn open_branch_versions(
        &mut self,
        dialog: Entity<BranchVersionsDialog>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &BranchVersionsEvent, window, cx| match event {
                BranchVersionsEvent::Done => {
                    this.branch_versions_handle.close(window, cx);
                    this.branch_versions = None;
                    cx.notify();
                }
            },
        );
        self.branch_versions = Some((dialog, events));
        self.branch_versions_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn branch_versions_dialog(&self) -> Option<&Entity<BranchVersionsDialog>> {
        self.branch_versions.as_ref().map(|(dialog, _)| dialog)
    }

    fn on_since_last_look(
        &mut self,
        _: &commands::ReviewSinceLastLook,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_since_last_look(None, window, cx);
    }

    fn on_branch_versions(
        &mut self,
        _: &commands::CompareBranchVersions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_branch_versions(window, cx);
    }

    fn render_branch_versions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup(
            "workspace.branch-versions.popup",
            "Compare Branch Versions",
            cx,
        )
        .max_w(px(640.))
        .when_some(
            self.branch_versions
                .as_ref()
                .map(|(dialog, _)| dialog.clone()),
            gpui_kit::ParentElement::child,
        );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.branch-versions",
            &self.branch_versions_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.branch_versions = None;
                cx.notify();
            });
            true
        })
    }

    #[must_use]
    pub fn repo_settings_sheet(&self) -> Option<&Entity<RepoSettingsSheet>> {
        self.repo_settings.as_ref().map(|(sheet, _)| sheet)
    }

    fn on_save_bundle(&mut self, _: &commands::SaveBundle, _: &mut Window, cx: &mut Context<Self>) {
        self.save_bundle(false, cx);
    }

    /// Shows what the person changed while resolving conflicts: the work
    /// tree against Git's own automatic merge, conflict markers and all.
    fn on_review_resolution(
        &mut self,
        _: &commands::ReviewResolution,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) else {
            return;
        };
        let repository = tab.model.read(cx).repository().clone();
        let (diff, conflict) = (tab.diff.downgrade(), tab.conflict.downgrade());
        let task = cx.background_spawn(async move { repository.auto_merge() });
        cx.spawn(async move |this, cx| {
            let auto_merge = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(tree) = auto_merge else {
                    this.message = Some(
                        "Nothing to compare with. Git keeps its own merge only while conflicts are waiting (Git 2.33 or later, with its usual merge strategy).".into(),
                    );
                    cx.notify();
                    return;
                };
                this.set_section(Section::Changes, cx);
                let _ = conflict.update(cx, |conflict, cx| {
                    conflict.hide();
                    cx.notify();
                });
                let _ = diff.update(cx, |diff, cx| diff.show_resolution(tree, cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// Copies the `git request-pull` summary for the current branch.
    fn on_request_pull(
        &mut self,
        _: &commands::RequestPull,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let Some(bonsai_git::Head::Branch { name, .. }) =
            model.read(cx).snapshot().map(|snapshot| &snapshot.head)
        else {
            self.message = Some("Switch to a branch first.".into());
            cx.notify();
            return;
        };
        let branch = name.clone();
        self.request_pull(&model, branch, cx);
    }

    /// Asks the remote for the summary of `branch` as pushed, then copies
    /// it.
    fn request_pull(
        &mut self,
        model: &Entity<RepositoryModel>,
        branch: String,
        cx: &mut Context<Self>,
    ) {
        let operation: SharedString = format!("Copy the pull request summary of {branch}").into();
        let slot = NoteSlot::default();
        let text = slot.clone();
        self.copy_after
            .push((model.entity_id(), operation.clone(), slot));
        model.update(cx, |model, cx| {
            model.run_network(
                operation,
                move |repository, _, cancel| {
                    let summary = repository.request_pull(&branch, None, Some(cancel))?;
                    if let Ok(mut slot) = text.lock() {
                        *slot = Some(summary);
                    }
                    Ok(())
                },
                cx,
            );
        });
    }

    /// Saves a copy of the history with everything in it replaced, for a
    /// bug report about Bonsai or Git that needs the history's shape.
    fn on_anonymized_copy(
        &mut self,
        _: &commands::AnonymizedCopy,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let root = model.read(cx).repository().root().to_path_buf();
        let name = root.file_name().map_or_else(
            || "repository".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let directory = root
            .parent()
            .map_or_else(|| root.clone(), Path::to_path_buf);
        let path = cx.prompt_for_new_path(&directory, Some(&format!("{name}-anonymized")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let operation: SharedString = format!(
                "Save an anonymized copy of {name} as {}",
                path.file_name().map_or_else(
                    || "a new folder".to_owned(),
                    |file| file.to_string_lossy().into_owned()
                )
            )
            .into();
            let slot = NoteSlot::default();
            let note = slot.clone();
            let _ = this.update(cx, |this, cx| {
                this.note_after
                    .push((model.entity_id(), operation.clone(), slot));
                model.update(cx, |model, cx| {
                    model.run_network(
                        operation,
                        move |repository, _, cancel| {
                            repository.anonymized_copy(&path, Some(&cancel))?;
                            if let Ok(mut line) = note.lock() {
                                *line = Some(format!(
                                    "Every name, message, path and file's contents is replaced; dates, time zones and the shape of the history stay. It's in {}. Look through it before you share it.",
                                    path.display()
                                ));
                            }
                            Ok(())
                        },
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    fn on_save_bundle_since(
        &mut self,
        _: &commands::SaveBundleSince,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_bundle(true, cx);
    }

    /// Fetch from Bundle: picks a bundle file and fetches its branches as
    /// `bundle/…`, beside the remote branches.
    fn on_fetch_bundle(
        &mut self,
        _: &commands::FetchBundle,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Fetch".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let file = path.file_name().map_or_else(
                || "a bundle".to_owned(),
                |file| file.to_string_lossy().into_owned(),
            );
            let name: SharedString = format!("Fetch {file}").into();
            let slot = NoteSlot::default();
            let note = slot.clone();
            let _ = this.update(cx, |this, cx| {
                this.note_after
                    .push((model.entity_id(), name.clone(), slot));
                model.update(cx, |model, cx| {
                    model.run_network(
                        name,
                        move |repository, progress, cancel| {
                            let fetched =
                                repository.fetch_bundle(&path, Some(progress), Some(cancel))?;
                            if let Ok(mut line) = note.lock() {
                                *line = fetched.note();
                            }
                            Ok(())
                        },
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// Asks where to save a bundle of the active repository: all of it, or
    /// only what's new since the last one.
    fn save_bundle(&mut self, since_last: bool, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let root = model.read(cx).repository().root().to_path_buf();
        let name = root.file_name().map_or_else(
            || "repository".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let directory = root
            .parent()
            .map_or_else(|| root.clone(), Path::to_path_buf);
        let suggested = if since_last {
            format!("{name}-{}.bundle", bundle_stamp())
        } else {
            format!("{name}.bundle")
        };
        let path = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let operation: SharedString = format!(
                "Save {name} as {}",
                path.file_name().map_or_else(
                    || "a bundle".to_owned(),
                    |file| file.to_string_lossy().into_owned()
                )
            )
            .into();
            let slot = NoteSlot::default();
            let note = slot.clone();
            let _ = this.update(cx, |this, cx| {
                if since_last {
                    this.note_after
                        .push((model.entity_id(), operation.clone(), slot));
                }
                model.update(cx, |model, cx| {
                    model.run(
                        operation,
                        move |repository| {
                            if since_last {
                                let saved = repository.save_bundle_since_last(&path)?;
                                if let Ok(mut line) = note.lock() {
                                    *line = saved.note();
                                }
                                Ok(())
                            } else {
                                repository.save_bundle(&path)
                            }
                        },
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// Opens Compare on the commits the current branch's last pull
    /// brought in.
    fn on_show_last_pull(
        &mut self,
        _: &commands::ShowLastPull,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let repository = model.read(cx).repository().clone();
        let pull = cx.background_spawn(async move { repository.last_pull() });
        cx.spawn(async move |this, cx| {
            let pull = pull.await;
            let _ = this.update(cx, |this, cx| {
                // Only into the tab it was asked in.
                if this.active_model() != Some(&model) {
                    return;
                }
                match pull {
                    Ok(Some(pull)) => {
                        this.compare(pull.since.as_str().to_owned(), pull.after.as_str().to_owned(), cx);
                    }
                    Ok(None) => {
                        this.message = Some(
                            "Nothing pulled yet. This branch has no pull in its history, so there's nothing to show. After the next pull, this shows the commits it brought in."
                                .into(),
                        );
                    }
                    Err(error) => this.message = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_split_folder(
        &mut self,
        _: &commands::SplitFolder,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let root = model.read(cx).repository().root().to_path_buf();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Split".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let inside = canonical(&chosen)
                    .strip_prefix(canonical(&root))
                    .ok()
                    .filter(|folder| !folder.as_os_str().is_empty())
                    .map(Path::to_path_buf);
                if let Some(folder) = inside {
                    this.split_folder(folder, cx);
                } else {
                    this.message = Some("Choose a folder inside this repository.".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Asks where the new repository goes, then splits `folder` (relative
    /// to the root) into it and opens it.
    fn split_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let root = model.read(cx).repository().root().to_path_buf();
        let directory = root
            .parent()
            .map_or_else(|| root.clone(), Path::to_path_buf);
        let suggested = folder
            .file_name()
            .map_or_else(|| "split".to_owned(), |n| n.to_string_lossy().into_owned());
        let path = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(destination))) = path.await else {
                return;
            };
            let name: SharedString = format!(
                "Split {} into {}",
                folder.display(),
                destination.file_name().map_or_else(
                    || destination.display().to_string(),
                    |n| n.to_string_lossy().into_owned()
                )
            )
            .into();
            let _ = this.update(cx, |this, cx| {
                this.open_after
                    .push((model.entity_id(), name.clone(), destination.clone()));
                model.update(cx, |model, cx| {
                    model.run_read_only(
                        name,
                        move |repository| {
                            repository.split_folder(&folder, &destination).map(|_| ())
                        },
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    fn on_apply_patch(&mut self, _: &commands::ApplyPatch, _: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome).cloned() else {
            return;
        };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Apply".into()),
        });
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else {
                return;
            };
            // Numbered patches (0001-…, 0002-…) apply in their order.
            paths.sort_by_key(|path| path.file_name().map(ToOwned::to_owned));
            let name = match &paths[..] {
                [] => return,
                [path] => path
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned()),
                paths => format!("{} patches", paths.len()),
            };
            model.update(cx, |model, cx| {
                model.run(
                    format!("Apply {name}"),
                    move |repository| repository.apply_patch_files(&paths).map(drop),
                    cx,
                );
            });
        })
        .detach();
    }

    fn on_repo_settings(
        &mut self,
        _: &commands::RepositorySettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_repo_settings(window, cx);
    }

    fn on_git_settings(
        &mut self,
        _: &commands::GitSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_git_settings(window, cx);
    }

    fn on_check_connection(
        &mut self,
        _: &commands::CheckConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_connection(None, window, cx);
    }

    fn render_connection(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.connection.popup", "Check Connection", cx)
            .max_w(px(620.))
            .when_some(
                self.connection.as_ref().map(|(sheet, _)| sheet.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.connection",
            &self.connection_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.connection = None;
                cx.notify();
            });
            true
        })
    }

    fn render_git_settings(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.git-settings.popup", "Git Settings", cx)
            .max_w(px(640.))
            .when_some(
                self.git_settings.as_ref().map(|(sheet, _)| sheet.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.git-settings",
            &self.git_settings_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.git_settings = None;
                cx.notify();
            });
            true
        })
    }

    fn render_repo_settings(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.repo-settings.popup", "Repository Settings", cx)
            .max_w(px(560.))
            .when_some(
                self.repo_settings.as_ref().map(|(sheet, _)| sheet.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.repo-settings",
            &self.repo_settings_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.repo_settings = None;
                cx.notify();
            });
            true
        })
    }

    #[must_use]
    pub fn settings_sheet(&self) -> Option<&Entity<SettingsSheet>> {
        self.settings.as_ref().map(|(sheet, _)| sheet)
    }

    fn on_settings(
        &mut self,
        _: &commands::ShowSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_settings(window, cx);
    }

    fn render_settings(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.settings.popup", "Settings", cx)
            .max_w(px(560.))
            .when_some(
                self.settings.as_ref().map(|(sheet, _)| sheet.clone()),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.settings",
            &self.settings_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.settings = None;
                cx.notify();
            });
            true
        })
    }

    // App sheets: About, Software Update, What's New, Keyboard Shortcuts.

    pub fn show_app_sheet(&mut self, sheet: AppSheet, window: &mut Window, cx: &mut Context<Self>) {
        self.app_sheet = Some(sheet);
        if !self.app_sheet_handle.is_open() {
            self.app_sheet_handle.open(window, cx);
        }
        cx.notify();
    }

    #[must_use]
    pub fn app_sheet(&self) -> Option<&AppSheet> {
        self.app_sheet.as_ref()
    }

    fn close_app_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.app_sheet_handle.close(window, cx);
        self.app_sheet = None;
        cx.notify();
    }

    fn render_app_sheet(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let sheet = self.app_sheet.clone();
        let this = cx.entity().downgrade();
        let close_target = this.clone();
        let close: crate::app_sheets::Close = std::rc::Rc::new(move |window, cx| {
            let _ = close_target.update(cx, |this, cx| this.close_app_sheet(window, cx));
        });
        let updater = crate::updater::get(cx);
        dialog_with(
            "workspace.app-sheet",
            &self.app_sheet_handle,
            move |window, cx| match &sheet {
                Some(sheet) => {
                    crate::app_sheets::render(sheet, updater.as_ref(), close, window, cx)
                }
                None => div().into_any_element(),
            },
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.app_sheet = None;
                cx.notify();
            });
            true
        })
    }

    fn on_updater_event(
        &mut self,
        updater: &Entity<Updater>,
        event: &UpdaterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let showing = self.app_sheet == Some(AppSheet::Update);
        match event {
            UpdaterEvent::Checked { manual: true } => {
                self.show_app_sheet(AppSheet::Update, window, cx);
            }
            UpdaterEvent::Checked { manual: false } if !showing => {
                let Some(version) = updater.read(cx).offer().map(|o| o.version().to_string())
                else {
                    return;
                };
                let this = cx.entity().downgrade();
                let notice = Notice::new(format!("Bonsai {version} is available"))
                    .description("See what's new and install it in a click.")
                    .persistent()
                    .cancel("Later")
                    .action("What's New", move |window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.show_app_sheet(AppSheet::Update, window, cx);
                        });
                    });
                self.toasts.update(cx, |toasts, cx| {
                    toasts.dismiss(&SharedString::from("workspace.update"), cx);
                    toasts.push("workspace.update", notice, cx);
                });
            }
            UpdaterEvent::Ready if !showing => {
                let updater = updater.downgrade();
                let notice = Notice::new("Bonsai is ready to update")
                    .description("It installs the next time Bonsai quits.")
                    .persistent()
                    .cancel("Later")
                    .action("Relaunch Now", move |_, cx| {
                        let _ = updater.update(cx, |u, cx| u.install(true, cx));
                    });
                self.toasts.update(cx, |toasts, cx| {
                    toasts.dismiss(&SharedString::from("workspace.update"), cx);
                    toasts.push("workspace.update", notice, cx);
                });
            }
            UpdaterEvent::Failed { .. } if !showing => {
                if let UpdateStatus::Failed(error) = updater.read(cx).status() {
                    self.message = Some(format!("Bonsai couldn't update\n{error}").into());
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// After Bonsai updated itself, offers what's new once.
    fn greet_update(&mut self, cx: &mut Context<Self>) {
        let current = crate::updater::Version::current();
        let last = self
            .session
            .last_version
            .as_deref()
            .and_then(crate::updater::Version::parse);
        self.session.last_version = Some(current.to_string());
        let Some(last) = last.filter(|last| *last < current) else {
            return;
        };
        let this = cx.entity().downgrade();
        let notice = Notice::new(format!("Bonsai updated to {current}"))
            .description(format!("From {last}. Here's what changed."))
            .timeout(std::time::Duration::from_secs(12))
            .cancel("Dismiss")
            .action("What's New", move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.show_app_sheet(AppSheet::whats_new(Some(&last)), window, cx);
                });
            });
        self.toasts.update(cx, |toasts, cx| {
            toasts.push("workspace.updated", notice, cx);
        });
    }

    /// Saves the window's frame half a second after it last changed.
    fn remember_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (bounds, maximized, fullscreen) = match window.window_bounds() {
            gpui_kit::WindowBounds::Windowed(b) => (b, false, false),
            gpui_kit::WindowBounds::Maximized(b) => (b, true, false),
            gpui_kit::WindowBounds::Fullscreen(b) => (b, false, true),
        };
        self.session.window = Some(crate::session::WindowState {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
            maximized,
            fullscreen,
        });
        self.window_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, _| this.save_session());
        }));
    }

    fn on_about(&mut self, _: &commands::ShowAbout, window: &mut Window, cx: &mut Context<Self>) {
        self.show_app_sheet(AppSheet::About, window, cx);
    }

    fn on_check_updates(
        &mut self,
        _: &commands::CheckForUpdates,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match crate::updater::get(cx) {
            Some(updater) => {
                // Show the sheet at once; it fills in as the check finishes.
                // An update already on offer needs no new check.
                self.show_app_sheet(AppSheet::Update, window, cx);
                if !updater.read(cx).has_update() {
                    updater.update(cx, |u, cx| u.check(true, cx));
                }
            }
            None => cx.open_url(crate::updater::RELEASES_PAGE),
        }
    }

    fn on_shortcuts(
        &mut self,
        _: &commands::ShowKeyboardShortcuts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_app_sheet(AppSheet::Shortcuts, window, cx);
    }

    fn on_release_notes(
        &mut self,
        _: &commands::ShowReleaseNotes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_app_sheet(AppSheet::whats_new(None), window, cx);
    }

    fn on_minimize(&mut self, _: &commands::Minimize, window: &mut Window, _: &mut Context<Self>) {
        window.minimize_window();
    }

    fn on_zoom(&mut self, _: &commands::Zoom, window: &mut Window, _: &mut Context<Self>) {
        window.zoom_window();
    }

    fn on_full_screen(
        &mut self,
        _: &commands::ToggleFullScreen,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.toggle_fullscreen();
    }

    /// The open repository's folder, unless the Welcome screen shows.
    fn active_root(&self, cx: &Context<Self>) -> Option<PathBuf> {
        self.active_model()
            .filter(|_| !self.welcome)
            .map(|model| model.read(cx).repository().root().to_path_buf())
    }

    fn on_reveal(&mut self, _: &commands::RevealInFinder, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(root) = self.active_root(cx) {
            cx.reveal_path(&root);
        }
    }

    fn on_open_editor(
        &mut self,
        _: &commands::OpenInEditor,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(root) = self.active_root(cx) {
            crate::settings::open_in_editor(&root, cx);
        }
    }

    fn on_copy_path(
        &mut self,
        _: &commands::CopyRepositoryPath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(root) = self.active_root(cx) {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                root.display().to_string(),
            ));
            self.toasts.update(cx, |toasts, cx| {
                toasts.push(
                    "workspace.copied-path",
                    Notice::new("Copied the repository's path"),
                    cx,
                );
            });
        }
    }

    fn on_terminal(
        &mut self,
        _: &commands::OpenInTerminal,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(model) = self.active_model().filter(|_| !self.welcome) {
            let root = model.read(cx).repository().root().to_path_buf();
            if let Err(error) = crate::settings::open_terminal(&root, cx) {
                self.message = Some(error.into());
                cx.notify();
            }
        }
    }

    /// Opens the repository's page on GitHub, GitLab or Bitbucket.
    fn on_open_web(&mut self, _: &commands::OpenOnWeb, _: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().filter(|_| !self.welcome) else {
            return;
        };
        if let Some(web) = model
            .read(cx)
            .snapshot()
            .and_then(|s| crate::web::repository_web(s, cx))
        {
            cx.open_url(&web.home);
        } else {
            self.message =
                Some("This repository has no remote on GitHub, GitLab, Bitbucket, Gitea or Azure DevOps.".into());
            cx.notify();
        }
    }

    fn on_accounts(
        &mut self,
        _: &commands::ManageAccounts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_accounts(window, cx);
    }

    fn render_accounts(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.accounts.popup", "Accounts", cx)
            .max_w(px(540.))
            .when_some(self.accounts.clone(), gpui_kit::ParentElement::child);
        let this = cx.entity().downgrade();
        dialog(
            "workspace.accounts",
            &self.accounts_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.accounts = None;
                workspace.remote_browser = None;
                cx.notify();
            });
            true
        })
    }

    /// Reads each recent repository's branch and changes in the
    /// background for the Welcome screen, at most every
    /// [`RECENT_SUMMARY_AGE`].
    fn load_recent_summaries(&mut self, cx: &mut Context<Self>) {
        if self.recent_summaries_task.is_some()
            || self
                .recent_summaries_at
                .is_some_and(|at| at.elapsed() < RECENT_SUMMARY_AGE)
        {
            return;
        }
        let Ok(git) = self.git.clone() else {
            return;
        };
        let paths: Vec<PathBuf> = self
            .session
            .pinned
            .iter()
            .chain(self.session.unpinned_recents())
            .filter(|path| path.exists())
            .cloned()
            .collect();
        if paths.is_empty() {
            return;
        }
        self.recent_summaries_task = Some(cx.spawn(async move |this, cx| {
            let summaries = cx
                .background_executor()
                .spawn(async move { recent_summaries(&git, paths) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.recent_summaries = summaries;
                this.recent_summaries_at = Some(Instant::now());
                this.recent_summaries_task = None;
                cx.notify();
            });
        }));
    }

    /// Builds the Welcome screen's remote browser with the Keychain and the
    /// system's HTTP.
    fn ensure_remote_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Without a session file (tests), there is no accounts file either.
        if self.remote_browser.is_some() || self.git.is_err() || self.session_path.is_none() {
            return;
        }
        let accounts = Accounts::load(
            self.accounts_path(),
            std::sync::Arc::from(bonsai_keychain::default_store()),
        );
        let client = crate::http::default_client();
        self.set_remote_browser(accounts, client, window, cx);
    }

    pub fn set_remote_browser(
        &mut self,
        accounts: Accounts,
        client: std::sync::Arc<dyn bonsai_providers::HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let recents = self.session.recents.clone();
        let browser = cx.new(|cx| RemoteBrowser::new(accounts, client, recents, window, cx));
        let events = cx.subscribe_in(
            &browser,
            window,
            |this, _, event: &RemoteBrowserEvent, window, cx| match event {
                RemoteBrowserEvent::Clone(url) => this.show_clone(Some(url), window, cx),
                RemoteBrowserEvent::Open(path) => this.open_recent(path, cx),
                RemoteBrowserEvent::OpenPull(path, number) => {
                    this.open_recent(path, cx);
                    if !this.welcome {
                        this.show_branch_pull(*number, cx);
                    }
                }
                RemoteBrowserEvent::ManageAccounts => this.show_accounts(window, cx),
            },
        );
        self.remote_browser = Some((browser, events));
        cx.notify();
    }

    #[must_use]
    pub fn remote_browser(&self) -> Option<&Entity<RemoteBrowser>> {
        self.remote_browser.as_ref().map(|(browser, _)| browser)
    }

    /// Shows the app's inbox of every account, when there is one: in each
    /// tab's Inbox (Everywhere) and on Welcome. Tells it when the window
    /// comes to the front or leaves, and shows what a system notification
    /// asks for.
    pub fn connect_global_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inbox) = crate::global_inbox::get(cx) else {
            return;
        };
        let view = |compact: bool, window: &mut Window, cx: &mut Context<Self>| {
            let view = cx.new(|cx| {
                let mut view = GlobalInboxView::new(inbox.clone(), cx);
                view.set_compact(compact);
                view
            });
            let events = cx.subscribe_in(&view, window, Self::on_global_inbox_event);
            (view, events)
        };
        let everywhere = view(false, window, cx);
        let welcome = view(true, window, cx);
        for tab in &self.tabs {
            let view = everywhere.0.clone();
            tab.inbox
                .update(cx, |inbox, cx| inbox.set_everywhere(view, cx));
        }
        self.everywhere = Some(everywhere);
        self.welcome_inbox = Some(welcome);
        let ci_opens = crate::ci_notify::opens(cx);
        self.global_inbox_events = vec![
            cx.observe_in(&inbox, window, |this, inbox, window, cx| {
                if window.is_window_active()
                    && let Some(item) = inbox.update(cx, |inbox, _| inbox.take_pending_open())
                {
                    this.show_everywhere(item, cx);
                }
                cx.notify();
            }),
            cx.observe_in(&ci_opens, window, |this, opens, window, cx| {
                if window.is_window_active()
                    && let Some(target) = opens.update(cx, |opens, _| opens.take_pending_open())
                {
                    this.show_ci_run(&target, cx);
                }
            }),
            cx.observe_window_activation(window, move |this, window, cx| {
                let active = window.is_window_active();
                if let Some(inbox) = crate::global_inbox::get(cx) {
                    inbox.update(cx, |inbox, cx| inbox.set_active(active, cx));
                }
                // A CI notification clicked while Bonsai was behind
                // waits for the window it brings to the front.
                if active {
                    let opens = crate::ci_notify::opens(cx);
                    if let Some(target) = opens.update(cx, |opens, _| opens.take_pending_open()) {
                        this.show_ci_run(&target, cx);
                    }
                }
            }),
        ];
    }

    /// The Inbox's Everywhere list, if the app reads every account's inbox.
    #[must_use]
    pub fn everywhere_view(&self) -> Option<Entity<GlobalInboxView>> {
        self.everywhere.as_ref().map(|(view, _)| view.clone())
    }

    /// The Welcome screen's inbox card.
    #[must_use]
    pub fn welcome_inbox(&self) -> Option<Entity<GlobalInboxView>> {
        self.welcome_inbox.as_ref().map(|(view, _)| view.clone())
    }

    /// Opens the Inbox scoped Everywhere, at `item` (an account and a
    /// notification id). With no repository open, the item opens directly.
    pub fn show_everywhere(&mut self, item: crate::global_inbox::ItemId, cx: &mut Context<Self>) {
        if self.tabs.is_empty() || self.welcome {
            if let Some(view) = self.welcome_inbox() {
                view.update(cx, |view, cx| view.open(&item, cx));
            }
            return;
        }
        if let Some(view) = self.everywhere_view() {
            view.update(cx, |view, cx| view.select(item, cx));
        }
        if let Some(inbox) = self.inbox_view() {
            inbox.update(cx, |inbox, cx| inbox.set_scope(InboxScope::Everywhere, cx));
        }
        self.set_section(Section::Inbox, cx);
    }

    /// The repositories the inbox can find clones among: pinned, recent and
    /// open ones.
    fn known_repositories(&self, cx: &gpui_kit::App) -> Vec<PathBuf> {
        self.session
            .pinned
            .iter()
            .chain(&self.session.recents)
            .cloned()
            .chain(
                self.tabs
                    .iter()
                    .map(|tab| tab.model.read(cx).repository().root().to_path_buf()),
            )
            .collect()
    }

    /// Keeps the inbox's list of local clones current.
    fn scan_inbox_clones(&self, cx: &mut Context<Self>) {
        let paths = self.known_repositories(cx);
        for view in [self.everywhere_view(), self.welcome_inbox()]
            .into_iter()
            .flatten()
        {
            let paths = paths.clone();
            view.update(cx, |view, cx| view.set_local_paths(paths, cx));
        }
    }

    fn on_global_inbox_event(
        &mut self,
        _: &Entity<GlobalInboxView>,
        event: &GlobalInboxEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            GlobalInboxEvent::Open {
                path,
                subject,
                number,
            } => {
                self.welcome = false;
                if !path.exists() {
                    // Says it moved.
                    self.open_recent(path, cx);
                    return;
                }
                if let Err(error) = self.open_path(path, true, cx) {
                    self.message = Some(error);
                    cx.notify();
                    return;
                }
                let section = match subject {
                    bonsai_providers::NotificationSubject::PullRequest => Section::PullRequests,
                    bonsai_providers::NotificationSubject::Issue => Section::Issues,
                    _ => Section::Changes,
                };
                match number {
                    Some(number) if section != Section::Changes => {
                        self.show_hosted_item(section, *number, cx);
                    }
                    _ => self.set_section(Section::Changes, cx),
                }
            }
            GlobalInboxEvent::Clone(url) => self.show_clone(Some(url), window, cx),
        }
        cx.notify();
    }

    /// Opens Publish for the active repository.
    pub fn show_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = Accounts::load(
            self.accounts_path(),
            std::sync::Arc::from(bonsai_keychain::default_store()),
        );
        let client = std::sync::Arc::new(crate::http::CurlClient::default());
        self.show_publish_with(accounts, client, window, cx);
    }

    pub fn show_publish_with(
        &mut self,
        accounts: Accounts,
        client: std::sync::Arc<dyn bonsai_providers::HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().cloned().filter(|_| !self.welcome) else {
            return;
        };
        let sheet = cx.new(|cx| PublishSheet::new(model, accounts, client, window, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &PublishEvent, window, cx| {
                this.publish_handle.close(window, cx);
                this.publish = None;
                if matches!(event, PublishEvent::ManageAccounts) {
                    this.show_accounts(window, cx);
                }
                cx.notify();
            },
        );
        self.publish = Some((sheet, events));
        self.publish_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn publish_sheet(&self) -> Option<&Entity<PublishSheet>> {
        self.publish.as_ref().map(|(sheet, _)| sheet)
    }

    fn on_publish(
        &mut self,
        _: &commands::PublishRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_publish(window, cx);
    }

    fn on_create_pull_request(
        &mut self,
        _: &commands::CreatePullRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_create_pull(window, cx);
    }

    /// Opens New Pull Request for the active repository's hosted remote,
    /// showing Pull Requests behind it.
    pub fn show_create_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A branch just made from a commit in History is pushed as the
        // sheet opens.
        let start = self.create_pull_request_for.take();
        if self.welcome || self.tabs.is_empty() {
            return;
        }
        self.set_section(Section::PullRequests, cx);
        let Some(view) = self.ensure_hosted(cx) else {
            return;
        };
        let Some(target) = view.read(cx).target().cloned() else {
            // The section explains what is missing: a remote or an account.
            return;
        };
        let env = self.hosted_env();
        let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
        let model = self.tabs[self.active].model.clone();
        let push = start.is_some();
        let sheet = cx.new(|cx| {
            let mut sheet = CreatePullSheet::new(
                model,
                target,
                &accounts,
                env.client.clone(),
                start,
                window,
                cx,
            );
            if push {
                sheet.push_now(cx);
            }
            sheet
        });
        let list = view.downgrade();
        let events = cx.subscribe_in(
            &sheet,
            window,
            move |this, _, event: &CreatePullEvent, window, cx| match event {
                CreatePullEvent::Dismissed => {
                    this.create_pull_handle.close(window, cx);
                    this.create_pull = None;
                    cx.notify();
                }
                CreatePullEvent::Created(pull) => {
                    let item = crate::hosted::Item::from((**pull).clone());
                    let _ = list.update(cx, |list, cx| list.show_created(item, cx));
                    // The branch has a pull request now: its badge and
                    // the sync bar say so without waiting for a fetch. The
                    // tab is the list's, which needn't be in front by now.
                    if let Some(tab) = this.tabs.iter().find(|tab| {
                        tab.pulls
                            .as_ref()
                            .is_some_and(|(view, _)| view.entity_id() == list.entity_id())
                    }) {
                        tab.branch_pull
                            .update(cx, |pulls, cx| pulls.refresh(true, cx));
                    }
                }
            },
        );
        self.create_pull = Some((sheet, events));
        self.create_pull_handle.open(window, cx);
        cx.notify();
    }

    fn on_fork(&mut self, _: &commands::ForkRepository, _: &mut Window, cx: &mut Context<Self>) {
        self.fork_repository(cx);
    }

    /// Forks the active repository on its host, from Pull Requests, where
    /// the fork's progress and remote show.
    pub fn fork_repository(&mut self, cx: &mut Context<Self>) {
        if self.welcome || self.tabs.is_empty() {
            return;
        }
        self.set_section(Section::PullRequests, cx);
        if let Some(view) = self.ensure_hosted(cx) {
            view.update(cx, HostedView::fork);
        }
    }

    fn on_new_issue(
        &mut self,
        _: &commands::NewIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_new_issue(window, cx);
    }

    /// Opens New Issue for the active repository's hosted remote, showing
    /// Issues behind it.
    pub fn show_new_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.welcome || self.tabs.is_empty() {
            return;
        }
        self.set_section(Section::Issues, cx);
        let Some(view) = self.ensure_hosted(cx) else {
            return;
        };
        let Some(target) = view.read(cx).target().cloned() else {
            return;
        };
        let env = self.hosted_env();
        if !crate::accounts::account_provider(&target.connected.account, env.client.clone())
            .has_issues()
        {
            self.message = Some(
                format!(
                    "{} has no issue tracker.",
                    target.connected.account.kind.name()
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
        let root = self.tabs[self.active]
            .model
            .read(cx)
            .repository()
            .root()
            .to_owned();
        let sheet = cx.new(|cx| {
            let mut sheet = NewIssueSheet::new(target, &accounts, env.client.clone(), window, cx);
            sheet.set_templates(crate::templates::issue_templates(&root), window, cx);
            sheet
        });
        let list = view.downgrade();
        let events = cx.subscribe_in(
            &sheet,
            window,
            move |this, _, event: &NewIssueEvent, window, cx| match event {
                NewIssueEvent::Dismissed => {
                    this.new_issue_handle.close(window, cx);
                    this.new_issue = None;
                    cx.notify();
                }
                NewIssueEvent::Created(issue) => {
                    let item = crate::hosted::Item::from((**issue).clone());
                    let _ = list.update(cx, |list, cx| list.show_created(item, cx));
                }
            },
        );
        self.new_issue = Some((sheet, events));
        self.new_issue_handle.open(window, cx);
        cx.notify();
    }

    /// Opens Create Release for `tag` in the active repository.
    pub fn show_release(&mut self, tag: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_release_sheet(Err(tag), window, cx);
    }

    /// Opens Edit Release for a release of the active repository.
    pub fn show_release_edit(
        &mut self,
        release: bonsai_providers::Release,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_release_sheet(Ok(release), window, cx);
    }

    /// The release sheet: editing a release, or creating one for a tag.
    fn open_release_sheet(
        &mut self,
        release: Result<bonsai_providers::Release, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.active_model().cloned() else {
            return;
        };
        let env = self.hosted_env();
        let accounts = Accounts::load(env.accounts_path.clone(), env.store.clone());
        let (repository, target) = {
            let model = model.read(cx);
            (
                model.repository().clone(),
                crate::hosted::release_target(model.snapshot(), accounts.list()),
            )
        };
        let sheet = cx.new(|cx| match release {
            Ok(release) => ReleaseSheet::edit(
                release,
                target,
                repository,
                &accounts,
                env.client.clone(),
                window,
                cx,
            ),
            Err(tag) => ReleaseSheet::new(
                tag,
                target,
                repository,
                &accounts,
                env.client.clone(),
                window,
                cx,
            ),
        });
        let events = cx.subscribe_in(
            &sheet,
            window,
            move |this, _, event: &ReleaseEvent, window, cx| {
                if let ReleaseEvent::Saved(release) = event {
                    if let Some(view) = this.releases_view() {
                        let release = (**release).clone();
                        view.update(cx, |view, cx| view.saved(release, cx));
                    }
                    return;
                }
                this.release_handle.close(window, cx);
                this.release = None;
                if matches!(event, ReleaseEvent::ManageAccounts) {
                    this.sheet_request = Some(SheetRequest::Accounts);
                }
                cx.notify();
            },
        );
        self.release = Some((sheet, events));
        self.release_handle.open(window, cx);
        cx.notify();
    }

    #[must_use]
    pub fn release_sheet(&self) -> Option<&Entity<ReleaseSheet>> {
        self.release.as_ref().map(|(sheet, _)| sheet)
    }

    fn render_release(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let editing = self.release_sheet().is_some_and(|sheet| {
            matches!(sheet.read(cx).mode(), crate::release_sheet::Mode::Edit(_))
        });
        let label = if editing {
            "Edit Release"
        } else {
            "Create Release"
        };
        let popup = dialog_popup("workspace.release.popup", label, cx)
            .max_w(px(600.))
            .when_some(
                self.release_sheet().cloned(),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog("workspace.release", &self.release_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.release = None;
                    cx.notify();
                });
                true
            },
        )
    }

    #[must_use]
    pub fn new_issue_sheet(&self) -> Option<&Entity<NewIssueSheet>> {
        self.new_issue.as_ref().map(|(sheet, _)| sheet)
    }

    fn render_new_issue(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.new-issue.popup", "New Issue", cx)
            .max_w(px(560.))
            .when_some(
                self.new_issue_sheet().cloned(),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.new-issue",
            &self.new_issue_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.new_issue = None;
                cx.notify();
            });
            true
        })
    }

    #[must_use]
    pub fn create_pull_sheet(&self) -> Option<&Entity<CreatePullSheet>> {
        self.create_pull.as_ref().map(|(sheet, _)| sheet)
    }

    fn render_create_pull(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.create-pull.popup", "New Pull Request", cx)
            .max_w(px(560.))
            .when_some(
                self.create_pull_sheet().cloned(),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog(
            "workspace.create-pull",
            &self.create_pull_handle,
            popup,
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |workspace, cx| {
                workspace.create_pull = None;
                cx.notify();
            });
            true
        })
    }

    fn render_publish(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.publish.popup", "Publish Repository", cx)
            .max_w(px(520.))
            .when_some(
                self.publish_sheet().cloned(),
                gpui_kit::ParentElement::child,
            );
        let this = cx.entity().downgrade();
        dialog("workspace.publish", &self.publish_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.publish = None;
                    cx.notify();
                });
                true
            },
        )
    }

    fn render_purge(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let content = self.purge.clone();
        let popup = dialog_popup("workspace.purge.popup", "Purge from History", cx)
            .max_w(px(620.))
            .when_some(content.clone(), gpui_kit::ParentElement::child);
        dialog("workspace.purge", &self.purge_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                // A running purge can't be interrupted safely.
                !content
                    .as_ref()
                    .is_some_and(|sheet| sheet.read(cx).is_running())
            },
        )
    }

    fn render_lfs(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let content = self.lfs.as_ref().map(|(sheet, _)| sheet.clone());
        let popup = dialog_popup("workspace.lfs.popup", "Move Files into Git LFS", cx)
            .max_w(px(620.))
            .when_some(content.clone(), gpui_kit::ParentElement::child);
        dialog("workspace.lfs", &self.lfs_handle, popup, window, cx).on_cancel(move |_, _, cx| {
            // A running rewrite can't be interrupted safely.
            !content
                .as_ref()
                .is_some_and(|sheet| sheet.read(cx).is_running())
        })
    }

    fn render_authors(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let content = self.authors.as_ref().map(|(sheet, _)| sheet.clone());
        let popup = dialog_popup("workspace.authors.popup", "Fix Authors in History", cx)
            .max_w(px(620.))
            .when_some(content.clone(), gpui_kit::ParentElement::child);
        dialog("workspace.authors", &self.authors_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                // A running rewrite can't be interrupted safely.
                !content
                    .as_ref()
                    .is_some_and(|sheet| sheet.read(cx).is_running())
            },
        )
    }

    pub fn show_clone(&mut self, url: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(git) = self.git.clone() else { return };
        let parent = self
            .session
            .clone_parent
            .clone()
            .filter(|p| p.is_dir())
            .or_else(home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let dialog = cx.new(|cx| CloneDialog::new(git, parent, window, cx));
        // Open and recent repositories, to copy objects from.
        let mut known: Vec<PathBuf> = self
            .tabs
            .iter()
            .map(|tab| tab.model.read(cx).repository().root().to_path_buf())
            .collect();
        for path in &self.session.recents {
            if !known.contains(path) {
                known.push(path.clone());
            }
        }
        dialog.update(cx, |dialog, cx| dialog.set_known_repositories(known, cx));
        if let Some(url) = url {
            dialog.update(cx, |dialog, cx| dialog.set_url(url, window, cx));
        }
        self.clone_events = Some(cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &CloneEvent, window, cx| match event {
                CloneEvent::Cloned(path) => {
                    this.clone_handle.close(window, cx);
                    this.clone = None;
                    if let Err(error) = this.open_path(path, true, cx) {
                        this.message = Some(error);
                    }
                }
                CloneEvent::BundleUnused => {
                    this.toasts.update(cx, |toasts, cx| {
                        toasts.push(
                            "workspace.clone-bundle-unused",
                            Notice::new("Git couldn't use the bundle")
                                .description(
                                    "The clone downloaded everything from the server instead.",
                                )
                                .timeout(Duration::from_secs(10)),
                            cx,
                        );
                    });
                }
                CloneEvent::ParentChanged(parent) => {
                    this.session.clone_parent = Some(parent.clone());
                    this.save_session();
                }
                CloneEvent::Dismissed => {
                    this.clone_handle.close(window, cx);
                    this.clone = None;
                    cx.notify();
                }
            },
        ));
        self.clone_handle.open(window, cx);
        let target = dialog.downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = target.update(cx, |dialog, cx| dialog.focus(window, cx));
        });
        self.clone = Some(dialog);
        cx.notify();
    }

    #[must_use]
    pub fn clone_dialog(&self) -> Option<&Entity<CloneDialog>> {
        self.clone.as_ref()
    }

    #[must_use]
    pub fn new_repo_dialog(&self) -> Option<&Entity<NewRepoDialog>> {
        self.new_repo.as_ref()
    }

    #[must_use]
    pub fn is_showing_welcome(&self) -> bool {
        self.welcome || self.tabs.is_empty()
    }

    // Action handlers.

    fn on_new(&mut self, _: &commands::NewRepository, window: &mut Window, cx: &mut Context<Self>) {
        self.show_new_repo(window, cx);
    }

    fn on_clone(
        &mut self,
        _: &commands::CloneRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_clone(None, window, cx);
    }

    fn on_welcome(&mut self, _: &commands::ShowWelcome, _: &mut Window, cx: &mut Context<Self>) {
        self.welcome = true;
        cx.notify();
    }

    fn on_open(&mut self, _: &commands::OpenRepository, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_open(cx);
    }

    fn on_close_tab(
        &mut self,
        _: &commands::CloseTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.welcome && !self.tabs.is_empty() {
            self.welcome = false;
            cx.notify();
        } else if self.tabs.is_empty() {
            window.remove_window();
        } else {
            self.close_tab(self.active, cx);
        }
    }

    fn on_next_tab(&mut self, _: &commands::NextTab, _: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.select_tab((self.active + 1) % self.tabs.len(), cx);
        }
    }

    fn on_previous_tab(
        &mut self,
        _: &commands::PreviousTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tabs.is_empty() {
            self.select_tab((self.active + self.tabs.len() - 1) % self.tabs.len(), cx);
        }
    }

    fn on_palette(
        &mut self,
        _: &commands::ShowCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.active_model().cloned().filter(|_| !self.welcome);
        let snapshot = model.as_ref().and_then(|m| m.read(cx).snapshot().cloned());
        let hosted = snapshot.as_ref().is_some_and(|s| {
            s.remotes.iter().any(|r| {
                r.fetch_url
                    .as_deref()
                    .and_then(bonsai_providers::hosted_repository)
                    .is_some()
            })
        });
        self.palette_suggestions = palette::suggestions(snapshot.as_ref(), hosted);
        self.palette_hidden = snapshot.as_ref().map_or_default(|s| hidden_commands(s, cx));
        self.palette_aliases = snapshot.as_ref().map_or_default(|s| {
            s.aliases
                .iter()
                .map(|(name, definition)| (name.clone(), definition.clone()))
                .collect()
        });
        self.palette_generation += 1;
        self.palette.open(window, cx);
        cx.notify();
    }

    fn on_toggle_sidebar(
        &mut self,
        _: &commands::ToggleSidebar,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.sidebar_open = !self.session.sidebar_open;
        self.save_session();
        cx.notify();
    }

    /// Switches the list pane, and the diff pane to what that section has
    /// selected.
    pub fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
        let previous = self.section;
        self.section = section;
        // Any screen left may have had the keyboard: on a box of Pull
        // Requests or Issues, or on a hosted screen's list.
        self.refocus_from_hosted = true;
        if let Some(tab) = self.tabs.get(self.active) {
            if previous == Section::Reflog {
                tab.reflog.update(cx, |reflog, _| reflog.deactivate());
            }
            if previous == Section::Compare {
                tab.compare.update(cx, |compare, _| compare.deactivate());
            }
            if previous == Section::Insights {
                tab.insights.update(cx, |insights, _| insights.deactivate());
            }
            if previous == Section::Runs
                && let Some((runs, _)) = &tab.runs
            {
                runs.update(cx, |runs, _| runs.deactivate());
            }
            match section {
                Section::History => tab.history.update(cx, |history, cx| {
                    history.emit_selection(cx);
                    history.refresh_ci(cx);
                }),
                Section::Changes | Section::Activity => {
                    tab.changes.update(cx, ChangesView::refocus);
                }
                Section::Files => tab.files.update(cx, FilesView::activate),
                Section::Reflog => tab.reflog.update(cx, ReflogView::activate),
                Section::Insights => tab.insights.update(cx, InsightsView::activate),
                Section::Compare => tab.compare.update(cx, CompareView::activate),
                Section::PullRequests
                | Section::Issues
                | Section::Runs
                | Section::Releases
                | Section::Inbox
                | Section::Tools => {}
            }
        }
        self.show_hosted_section(cx);
        self.hosted_shown = self.hosted_showing(cx);
        self.hide_hosted(cx);
        cx.notify();
    }

    /// The tab and section that show, by the tab's id: none on Welcome,
    /// nor until the repository is read, when its remotes say which host
    /// to ask.
    fn hosted_showing(&self, cx: &gpui_kit::App) -> Option<(u64, Section)> {
        if self.welcome {
            return None;
        }
        self.tabs
            .get(self.active)
            .filter(|tab| tab.model.read(cx).snapshot().is_some())
            .map(|tab| (tab.id, self.section))
    }

    /// Builds the hosted screen that shows on the active tab, if it's
    /// one, and has it read what it shows.
    fn show_hosted_section(&mut self, cx: &mut Context<Self>) {
        let section = self.section;
        if section == Section::Runs
            && let Some(runs) = self.ensure_runs(cx)
        {
            runs.update(cx, RunsView::activate);
        }
        if section == Section::Releases
            && let Some(releases) = self.ensure_releases(cx)
        {
            releases.update(cx, ReleasesView::activate);
        }
        if section == Section::Inbox
            && let Some(inbox) = self.inbox_view()
        {
            inbox.update(cx, InboxView::activate);
        }
        if let Some(view) = self.ensure_hosted(cx) {
            view.update(cx, HostedView::activate);
        }
    }

    /// Stops every hosted screen that doesn't show (another tab's,
    /// another section's, all of them behind Welcome) reading what it
    /// watches: the CI runs while one is going, a pull request's checks
    /// while some run.
    fn hide_hosted(&self, cx: &mut Context<Self>) {
        let shown = self.hosted_showing(cx);
        for tab in &self.tabs {
            let in_front = |section| shown == Some((tab.id, section));
            if let Some((runs, _)) = &tab.runs
                && !in_front(Section::Runs)
            {
                runs.update(cx, |runs, _| runs.deactivate());
            }
            if let Some((releases, _)) = &tab.releases
                && !in_front(Section::Releases)
            {
                releases.update(cx, |releases, _| releases.deactivate());
            }
            if let Some((view, _)) = &tab.pulls {
                view.update(cx, |view, cx| {
                    view.set_shown(in_front(Section::PullRequests), cx);
                });
            }
            if let Some((view, _)) = &tab.issues {
                view.update(cx, |view, cx| view.set_shown(in_front(Section::Issues), cx));
            }
        }
    }

    /// Another tab came to the front, or Welcome came or went: the hosted
    /// screen that shows now is built and read as when its section is
    /// chosen, and those that don't stop reading. Without this, CI Runs
    /// and Releases on a tab that hadn't shown them were blank, and a
    /// hidden tab's runs were read every 20 seconds.
    fn sync_hosted_shown(&mut self, cx: &mut Context<Self>) {
        let shown = self.hosted_showing(cx);
        if shown == self.hosted_shown {
            return;
        }
        self.hosted_shown = shown;
        if shown.is_some() {
            self.show_hosted_section(cx);
        }
        self.hide_hosted(cx);
        self.refocus_from_hosted = true;
    }

    /// Takes the keyboard back from a hosted screen that no longer shows:
    /// its keys go to the window then, as Commit's ⌘Enter does.
    fn refocus_left_hosted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.refocus_from_hosted) {
            return;
        }
        let shown = (!self.welcome).then(|| self.hosted_view()).flatten();
        // In one of its boxes, or on its list.
        let showing = self.hosted_showing(cx);
        // Everywhere's list is one view every tab's Inbox shares: it's
        // left only when no tab shown draws it.
        let everywhere_drawn = self.tabs.iter().any(|tab| {
            showing == Some((tab.id, Section::Inbox))
                && tab.inbox.read(cx).scope() == InboxScope::Everywhere
        });
        let everywhere_left = !everywhere_drawn
            && self
                .everywhere_view()
                .is_some_and(|view| view.read(cx).list_focused(window));
        let left = everywhere_left
            || self.tabs.iter().any(|tab| {
                let hidden = |section| showing != Some((tab.id, section));
                [&tab.pulls, &tab.issues]
                    .into_iter()
                    .flatten()
                    .any(|(view, _)| {
                        let view_read = view.read(cx);
                        Some(view) != shown.as_ref()
                            && (view_read.has_focus(window, cx) || view_read.list_focused(window))
                    })
                    || tab.runs.as_ref().is_some_and(|(view, _)| {
                        hidden(Section::Runs) && view.read(cx).list_focused(window)
                    })
                    || tab.releases.as_ref().is_some_and(|(view, _)| {
                        hidden(Section::Releases) && view.read(cx).list_focused(window)
                    })
                    || (hidden(Section::Inbox) && tab.inbox.read(cx).own_list_focused(window))
            });
        // Or on nothing: what had it is gone with a tab that closed.
        if left || window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
    }

    /// Whether the keyboard is on the list of one of the hosted screens,
    /// on any tab.
    fn hosted_list_focused(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        self.tabs.iter().any(|tab| {
            [&tab.pulls, &tab.issues]
                .into_iter()
                .flatten()
                .any(|(view, _)| view.read(cx).list_focused(window))
                || tab
                    .runs
                    .as_ref()
                    .is_some_and(|(view, _)| view.read(cx).list_focused(window))
                || tab
                    .releases
                    .as_ref()
                    .is_some_and(|(view, _)| view.read(cx).list_focused(window))
                || tab.inbox.read(cx).list_focused(window, cx)
        })
    }

    /// Shows a hosted screen as its command asks: its list takes the
    /// keyboard, so the arrow keys move through it right away. Not when
    /// the screen already shows: what's being written there keeps it.
    fn show_hosted_list(&mut self, section: Section, cx: &mut Context<Self>) {
        self.focus_hosted_list = self.section != section;
        self.set_section(section, cx);
        cx.notify();
    }

    /// Gives the keyboard to the list of the hosted screen a command just
    /// asked for.
    fn focus_shown_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.focus_hosted_list) || self.welcome {
            return;
        }
        match self.section {
            Section::PullRequests | Section::Issues => {
                if let Some(view) = self.hosted_view() {
                    view.update(cx, |view, cx| view.focus_list(window, cx));
                }
            }
            Section::Runs => {
                if let Some(view) = self.runs_view() {
                    view.update(cx, |view, cx| view.focus_list(window, cx));
                }
            }
            Section::Releases => {
                if let Some(view) = self.releases_view() {
                    view.update(cx, |view, cx| view.focus_list(window, cx));
                }
            }
            Section::Inbox => {
                if let Some(view) = self.inbox_view() {
                    view.update(cx, |view, cx| view.focus_list(window, cx));
                }
            }
            _ => {}
        }
    }

    /// Accounts and HTTP for pull requests and issues, from now on.
    pub fn set_hosted_env(&mut self, env: HostedEnv, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.diff
                .update(cx, |diff, _| diff.set_hosted_env(env.clone()));
            tab.branch_pull
                .update(cx, |pull, cx| pull.set_hosted_env(env.clone(), cx));
            tab.inbox
                .update(cx, |inbox, cx| inbox.set_hosted_env(env.clone(), cx));
            tab.changes
                .update(cx, |changes, cx| changes.set_hosted_env(env.clone(), cx));
            tab.history
                .update(cx, |history, cx| history.set_hosted_env(env.clone(), cx));
            tab.commit_pulls
                .update(cx, |pulls, cx| pulls.set_hosted_env(env.clone(), cx));
        }
        self.hosted_env = Some(env);
    }

    fn hosted_env(&mut self) -> HostedEnv {
        if self.hosted_env.is_none() {
            self.hosted_env = Some(HostedEnv {
                accounts_path: self.accounts_path(),
                store: std::sync::Arc::from(bonsai_keychain::default_store()),
                client: crate::http::default_client(),
            });
        }
        self.hosted_env.clone().expect("set above")
    }

    /// The active tab's view for the current section, when that section is
    /// pull requests or issues, building it on first use.
    fn ensure_hosted(&mut self, cx: &mut Context<Self>) -> Option<Entity<HostedView>> {
        let kind = self.section.hosted()?;
        let active = self.active;
        let model = self.tabs.get(active)?.model.clone();
        let existing = {
            let tab = &self.tabs[active];
            match kind {
                HostedKind::PullRequests => &tab.pulls,
                HostedKind::Issues => &tab.issues,
            }
            .as_ref()
            .map(|(view, _)| view.clone())
        };
        if let Some(view) = existing {
            return Some(view);
        }
        let env = self.hosted_env();
        let branch_pull = self.tabs[active].branch_pull.clone();
        let changes = self.tabs[active].changes.clone();
        let view = cx.new(|cx| {
            let mut view = HostedView::new(kind, model, env, cx);
            view.set_branch_pull(branch_pull);
            view.set_changes(changes);
            view
        });
        let events = cx.subscribe(&view, |this, source, event: &HostedEvent, cx| match event {
            HostedEvent::ManageAccounts => {
                this.sheet_request = Some(SheetRequest::Accounts);
                cx.notify();
            }
            HostedEvent::CreateIssue => {
                this.sheet_request = Some(SheetRequest::NewIssue);
                cx.notify();
            }
            HostedEvent::CreatePullRequest => {
                this.sheet_request = Some(SheetRequest::CreatePull);
                cx.notify();
            }
            HostedEvent::CleanUpBranches => {
                this.sheet_request = Some(SheetRequest::CleanUp);
                cx.notify();
            }
            HostedEvent::AvailabilityChanged => {
                // The accounts read for the sign-in page may be up to
                // two seconds old: one the view no longer reads, or
                // not yet the one it does, would cover the view.
                this.connected.take();
                cx.notify();
            }
            HostedEvent::PullsChanged => {
                if let Some(tab) = this
                    .tabs
                    .iter()
                    .find(|tab| tab.pulls.as_ref().is_some_and(|(view, _)| *view == source))
                {
                    tab.branch_pull
                        .update(cx, |pulls, cx| pulls.refresh(true, cx));
                }
            }
            HostedEvent::OpenRepository(path) => {
                if let Err(error) = this.open_path(path, true, cx) {
                    this.message = Some(error);
                }
                cx.notify();
            }
            HostedEvent::ShowReference { number, pull } => {
                this.show_reference(&source, *number, *pull, cx);
            }
            HostedEvent::ShowIssue(number) => {
                this.show_hosted_item(Section::Issues, *number, cx);
            }
            HostedEvent::Compare { base, head } => {
                this.compare(base.clone(), head.clone(), cx);
            }
            HostedEvent::CompareSinceReview {
                number,
                base,
                head,
                reviewed_at,
            } => {
                if let Some(compare) = this.compare_view() {
                    let review = SinceReview {
                        number: *number,
                        reviewed_at: *reviewed_at,
                    };
                    compare.update(cx, |compare, cx| {
                        compare.set_since_review(base.clone(), head.clone(), review, cx);
                    });
                }
                this.set_section(Section::Compare, cx);
                cx.notify();
            }
            HostedEvent::ShowCiRun { run, job, url } => {
                this.set_section(Section::Runs, cx);
                if let Some(runs) = this.runs_view() {
                    runs.update(cx, |runs, cx| {
                        runs.open_run(*run, job.clone(), url.clone(), cx);
                    });
                } else if let Some(url) = url {
                    cx.open_url(url);
                }
                cx.notify();
            }
            HostedEvent::ShowCommit { sha, from } => {
                if let Some(history) = this.tabs.get(this.active).map(|tab| tab.history.clone()) {
                    let oid = Oid::new(sha.clone());
                    history.update(cx, |history, cx| match from {
                        Some(from) => history.reveal_from(&oid, from.clone(), cx),
                        None => history.reveal(&oid, cx),
                    });
                    this.set_section(Section::History, cx);
                }
            }
        });
        // Built behind other windows: its checks stop being read in a
        // while, as an older view's do.
        let in_front = self.in_front;
        view.update(cx, |view, cx| {
            view.set_in_front(in_front, cx);
            view.activate(cx);
        });
        let tab = &mut self.tabs[active];
        let slot = match kind {
            HostedKind::PullRequests => &mut tab.pulls,
            HostedKind::Issues => &mut tab.issues,
        };
        *slot = Some((view.clone(), events));
        Some(view)
    }

    /// The active tab's CI Runs view, building it on first use.
    fn ensure_runs(&mut self, cx: &mut Context<Self>) -> Option<Entity<RunsView>> {
        let active = self.active;
        let tab = self.tabs.get(active)?;
        if let Some((runs, _)) = &tab.runs {
            return Some(runs.clone());
        }
        let model = tab.model.clone();
        let env = self.hosted_env();
        let in_front = self.in_front;
        let runs = cx.new(|cx| {
            let mut runs = RunsView::new(model, env);
            // Built behind other windows: its runs stop being read in a
            // while, as an older view's do.
            runs.set_in_front(in_front, cx);
            runs
        });
        let events = cx.subscribe(&runs, |this, _, event: &RunsEvent, cx| match event {
            RunsEvent::OpenFile(path, line) => this.show_file_line(path, *line, cx),
        });
        self.tabs[active].runs = Some((runs.clone(), events));
        Some(runs)
    }

    /// The active tab's Releases view, building it on first use.
    fn ensure_releases(&mut self, cx: &mut Context<Self>) -> Option<Entity<ReleasesView>> {
        let active = self.active;
        let tab = self.tabs.get(active)?;
        if let Some((releases, _)) = &tab.releases {
            return Some(releases.clone());
        }
        let model = tab.model.clone();
        let env = self.hosted_env();
        let in_front = self.in_front;
        let releases = cx.new(|cx| {
            let mut releases = ReleasesView::new(model, env);
            // Built behind other windows: as CI Runs is.
            releases.set_in_front(in_front, cx);
            releases
        });
        let events = cx.subscribe(&releases, |this, _, event: &ReleasesEvent, cx| {
            match event {
                ReleasesEvent::Edit(release) => {
                    this.release_edit_requested = Some((**release).clone());
                }
            }
            cx.notify();
        });
        self.tabs[active].releases = Some((releases.clone(), events));
        Some(releases)
    }

    /// The active tab's Inbox.
    #[must_use]
    pub fn inbox_view(&self) -> Option<Entity<InboxView>> {
        Some(self.tabs.get(self.active)?.inbox.clone())
    }

    /// The active tab's Releases view, if it is built.
    #[must_use]
    pub fn releases_view(&self) -> Option<Entity<ReleasesView>> {
        self.tabs
            .get(self.active)?
            .releases
            .as_ref()
            .map(|(view, _)| view.clone())
    }

    /// The active tab's CI Runs view, if it is built.
    #[must_use]
    pub fn runs_view(&self) -> Option<Entity<RunsView>> {
        Some(self.tabs.get(self.active)?.runs.as_ref()?.0.clone())
    }

    /// Opens CI Runs in `target`'s repository, at its run, whose first
    /// failed job's log opens with it.
    pub fn show_ci_run(&mut self, target: &crate::ci_notify::CiTarget, cx: &mut Context<Self>) {
        if self.open_path(&target.root, true, cx).is_err() {
            return;
        }
        self.set_section(Section::Runs, cx);
        if let (Some(run), Some(runs)) = (target.run, self.runs_view()) {
            runs.update(cx, |runs, cx| runs.select(run, cx));
        }
        cx.notify();
    }

    /// Opens Pull Requests at the current branch's pull request.
    pub fn show_branch_pull(&mut self, number: u64, cx: &mut Context<Self>) {
        self.show_hosted_item(Section::PullRequests, number, cx);
    }

    /// Opens Pull Requests or Issues at `number`, reading its conversation.
    /// Opens `#number`, named in a comment shown by `source`: in the list
    /// that holds it, in Issues on hosts that number merge requests apart,
    /// or else on the host.
    fn show_reference(
        &mut self,
        source: &Entity<HostedView>,
        number: u64,
        pull: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let lists = |view: &Option<(Entity<HostedView>, Subscription)>| {
            view.as_ref()
                .is_some_and(|(view, _)| view.read(cx).lists(number))
        };
        let (in_pulls, in_issues) = (lists(&tab.pulls), lists(&tab.issues));
        let gitlab =
            source.read(cx).provider_kind() == Some(bonsai_providers::ProviderKind::GitLab);
        if pull || in_pulls {
            self.show_hosted_item(Section::PullRequests, number, cx);
        } else if in_issues || gitlab {
            self.show_hosted_item(Section::Issues, number, cx);
        } else if let Some(url) = source.read(cx).reference_url(number) {
            cx.open_url(&url);
        }
    }

    pub fn show_hosted_item(&mut self, section: Section, number: u64, cx: &mut Context<Self>) {
        self.set_section(section, cx);
        if let Some(view) = self.ensure_hosted(cx) {
            view.update(cx, |view, cx| {
                view.select(number, cx);
                view.load_conversation(cx);
            });
        }
        cx.notify();
    }

    /// Shows `oid`'s files in Files.
    pub fn browse_files(&mut self, oid: &Oid, cx: &mut Context<Self>) {
        let Some(files) = self.files_view() else {
            return;
        };
        let label: String = oid.as_str().chars().take(7).collect();
        files.update(cx, |files, cx| {
            files.set_revision(
                Some(Revision {
                    spec: oid.as_str().to_owned(),
                    label: label.into(),
                }),
                cx,
            );
        });
        self.set_section(Section::Files, cx);
        cx.notify();
    }

    /// Shows a work tree file in Files, scrolled to `line`.
    pub fn show_file_line(&mut self, path: &Path, line: usize, cx: &mut Context<Self>) {
        let Some(files) = self.files_view() else {
            return;
        };
        files.update(cx, |files, cx| {
            files.show_path(path, cx);
            files.open_hit(path, line, cx);
        });
        self.set_section(Section::Files, cx);
        cx.notify();
    }

    /// The active tab's Files view.
    #[must_use]
    pub fn files_view(&self) -> Option<Entity<FilesView>> {
        self.tabs.get(self.active).map(|tab| tab.files.clone())
    }

    /// The active tab's History view.
    #[must_use]
    pub fn history_view(&self) -> Option<Entity<HistoryView>> {
        self.tabs.get(self.active).map(|tab| tab.history.clone())
    }

    /// The active tab's view for the current section, if it is built.
    #[must_use]
    pub fn hosted_view(&self) -> Option<Entity<HostedView>> {
        let tab = self.tabs.get(self.active)?;
        match self.section.hosted()? {
            HostedKind::PullRequests => tab.pulls.as_ref(),
            HostedKind::Issues => tab.issues.as_ref(),
        }
        .map(|(view, _)| view.clone())
    }

    fn on_changes(&mut self, _: &commands::ShowChanges, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Changes, cx);
        cx.notify();
    }

    fn on_history(&mut self, _: &commands::ShowHistory, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::History, cx);
        cx.notify();
    }

    fn on_files(&mut self, _: &commands::ShowFiles, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Files, cx);
        cx.notify();
    }

    fn on_compare(&mut self, _: &commands::ShowCompare, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Compare, cx);
        cx.notify();
    }

    /// Opens Compare with `head` against `base`.
    pub fn compare(&mut self, base: String, head: String, cx: &mut Context<Self>) {
        if let Some(compare) = self.compare_view() {
            compare.update(cx, |compare, cx| compare.set(Some(base), Some(head), cx));
        }
        self.set_section(Section::Compare, cx);
        cx.notify();
    }

    /// The active tab's Compare view.
    #[must_use]
    pub fn compare_view(&self) -> Option<Entity<CompareView>> {
        self.tabs.get(self.active).map(|tab| tab.compare.clone())
    }

    fn on_tools(&mut self, _: &commands::ShowTools, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Tools, cx);
        cx.notify();
    }

    fn on_insights(&mut self, _: &commands::ShowInsights, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Insights, cx);
        cx.notify();
    }

    /// The active tab's Insights view.
    #[must_use]
    pub fn insights_view(&self) -> Option<Entity<InsightsView>> {
        self.tabs.get(self.active).map(|tab| tab.insights.clone())
    }

    fn on_reflog(&mut self, _: &commands::ShowReflog, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Reflog, cx);
        cx.notify();
    }

    /// The active tab's Reflog view.
    #[must_use]
    pub fn reflog_view(&self) -> Option<Entity<ReflogView>> {
        self.tabs.get(self.active).map(|tab| tab.reflog.clone())
    }

    fn on_activity(&mut self, _: &commands::ShowActivity, _: &mut Window, cx: &mut Context<Self>) {
        self.set_section(Section::Activity, cx);
        cx.notify();
    }

    fn on_pull_requests(
        &mut self,
        _: &commands::ShowPullRequests,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_hosted_list(Section::PullRequests, cx);
    }

    fn on_issues(&mut self, _: &commands::ShowIssues, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hosted_list(Section::Issues, cx);
    }

    fn on_runs(&mut self, _: &commands::ShowRuns, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hosted_list(Section::Runs, cx);
    }

    fn on_inbox(&mut self, _: &commands::ShowInbox, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hosted_list(Section::Inbox, cx);
    }

    fn on_releases(&mut self, _: &commands::ShowReleases, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hosted_list(Section::Releases, cx);
    }

    /// Opens the activity log at the command behind the error banner.
    pub fn show_message_details(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            tab.activity
                .update(cx, ActivityPanel::select_latest_failure);
        }
        self.set_section(Section::Activity, cx);
        cx.notify();
    }

    fn on_commit(&mut self, _: &commands::Commit, _: &mut Window, cx: &mut Context<Self>) {
        if self.welcome {
            return;
        }
        if let Some(changes) = self.tabs.get(self.active).map(|tab| tab.changes.clone()) {
            self.set_section(Section::Changes, cx);
            changes.update(cx, ChangesView::commit);
        }
    }

    fn on_commit_and_push(
        &mut self,
        _: &commands::CommitAndPush,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.welcome {
            return;
        }
        if let Some(changes) = self.tabs.get(self.active).map(|tab| tab.changes.clone()) {
            self.set_section(Section::Changes, cx);
            changes.update(cx, ChangesView::commit_and_push);
        }
    }

    fn on_absorb_staged(
        &mut self,
        _: &commands::AbsorbStaged,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.welcome {
            return;
        }
        if let Some(changes) = self.tabs.get(self.active).map(|tab| tab.changes.clone()) {
            self.set_section(Section::Changes, cx);
            changes.update(cx, ChangesView::plan_absorb);
        }
    }

    fn active_refs(&self) -> Option<Entity<RefsPanel>> {
        self.tabs
            .get(self.active)
            .filter(|_| !self.welcome)
            .map(|tab| tab.refs.clone())
    }

    fn active_sync(&self) -> Option<Entity<SyncBar>> {
        self.tabs
            .get(self.active)
            .filter(|_| !self.welcome)
            .map(|tab| tab.sync.clone())
    }

    /// Fetches every open tab through its own queue, and every pinned and
    /// recent repository that isn't open in the background, then says
    /// how it went.
    fn on_fetch_all(&mut self, _: &commands::FetchAll, _: &mut Window, cx: &mut Context<Self>) {
        self.fetch_all(cx);
    }

    pub fn fetch_all(&mut self, cx: &mut Context<Self>) {
        // A second press stops it.
        if let Some(cancel) = self.fetch_all.take() {
            cancel.cancel();
            self.toasts.update(cx, |toasts, cx| {
                toasts.dismiss(&SharedString::from("workspace.fetch-all"), cx);
                toasts.push(
                    "workspace.fetch-all",
                    Notice::new("Stopped fetching")
                        .description("Open tabs finish what they started.")
                        .timeout(Duration::from_secs(5)),
                    cx,
                );
            });
            cx.notify();
            return;
        }
        let Ok(git) = self.git.clone() else {
            self.message = Some("Bonsai can't find Git, so it can't fetch.".into());
            cx.notify();
            return;
        };
        let mut open = std::collections::HashSet::new();
        let mut open_count = 0;
        for tab in &self.tabs {
            let model = tab.model.clone();
            let common = model.read(cx).repository().common_dir();
            open.insert(canonical(&common));
            let no_remotes = model
                .read(cx)
                .snapshot()
                .is_some_and(|snapshot| snapshot.remotes.is_empty());
            if no_remotes {
                continue;
            }
            open_count += 1;
            if model.read(cx).is_pending(FETCH_ALL_REMOTES) {
                continue;
            }
            model.update(cx, |model, cx| {
                model.run_network(
                    FETCH_ALL_REMOTES,
                    |repository, progress, cancel| {
                        repository.fetch(None, true, Some(progress), Some(cancel))
                    },
                    cx,
                );
            });
        }
        let paths: Vec<PathBuf> = self
            .session
            .pinned
            .iter()
            .chain(self.session.unpinned_recents())
            .cloned()
            .collect();
        let cancel = bonsai_git::CancelToken::new();
        self.fetch_all = Some(cancel.clone());
        cx.notify();
        let git = fetch_all::unattended(&git);
        let task = cx.background_spawn({
            let cancel = cancel.clone();
            async move {
                fetch_all::fetch_repositories(&git, &paths, open, fetch_all::STALL_LIMIT, &cancel)
            }
        });
        cx.spawn(async move |this, cx| {
            let results = task.await;
            let _ = this.update(cx, |this, cx| {
                // Stopped: say nothing more.
                let stopped = cancel.is_cancelled();
                if this
                    .fetch_all
                    .as_ref()
                    .is_some_and(|current| current.same(&cancel))
                {
                    this.fetch_all = None;
                }
                // What's ahead and behind changed.
                this.recent_summaries_task = None;
                this.recent_summaries_at = None;
                this.load_recent_summaries(cx);
                if !stopped {
                    let (title, description, failed) = fetch_all::summary(&results, open_count);
                    let mut notice = Notice::new(title);
                    notice = if failed {
                        notice.persistent()
                    } else {
                        notice.timeout(Duration::from_secs(8))
                    };
                    if let Some(description) = description {
                        notice = notice.description(description);
                    }
                    this.toasts.update(cx, |toasts, cx| {
                        toasts.dismiss(&SharedString::from("workspace.fetch-all"), cx);
                        toasts.push("workspace.fetch-all", notice, cx);
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn fetching_all(&self) -> bool {
        self.fetch_all.is_some()
    }

    fn on_fetch(&mut self, _: &commands::Fetch, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(sync) = self.active_sync() {
            sync.update(cx, SyncBar::fetch);
        }
    }

    fn on_stash(&mut self, _: &commands::StashChanges, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) {
            tab.refs
                .update(cx, |refs, cx| refs.show(RefDialog::StashChanges, cx));
        }
    }

    fn on_pull(&mut self, _: &commands::Pull, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(sync) = self.active_sync() {
            sync.update(cx, |sync, cx| {
                sync.pull(cx);
            });
        }
    }

    fn on_push(&mut self, _: &commands::Push, window: &mut Window, cx: &mut Context<Self>) {
        let no_remotes = self
            .active_model()
            .and_then(|m| m.read(cx).snapshot())
            .is_some_and(|s| s.remotes.is_empty());
        if no_remotes {
            self.show_publish(window, cx);
            return;
        }
        if let Some(sync) = self.active_sync() {
            let reason = sync.update(cx, SyncBar::push);
            if let Some(reason) = reason {
                self.message = Some(reason.into());
                cx.notify();
            }
        }
    }

    fn on_undo(&mut self, _: &commands::Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.step_history(false, cx);
    }

    fn on_redo(&mut self, _: &commands::Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.step_history(true, cx);
    }

    /// Undoes or redoes the active repository's newest operation, or says
    /// there's nothing to.
    fn step_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        let Some(model) = self.active_model().cloned() else {
            return;
        };
        let stepped = model.update(
            cx,
            |model, cx| {
                if redo { model.redo(cx) } else { model.undo(cx) }
            },
        );
        if !stepped {
            let title = if redo {
                "Nothing to redo"
            } else {
                "Nothing to undo"
            };
            self.toasts.update(cx, |toasts, cx| {
                toasts.dismiss(&SharedString::from("workspace.done"), cx);
                toasts.push(
                    "workspace.done",
                    Notice::new(title)
                        .description("Bonsai can undo commits, switches, discards, branch, tag and stash changes, merges, pulls and resets it made.")
                        .timeout(std::time::Duration::from_secs(4)),
                    cx,
                );
            });
        }
    }

    fn on_refresh(&mut self, _: &commands::Refresh, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(model) = self.active_model() {
            model.update(cx, RepositoryModel::refresh);
        }
    }

    /// Trusts a folder another account owns, then opens it.
    fn trust_and_open(&mut self, folder: &Path, path: &Path, cx: &mut Context<Self>) {
        // Trusting a folder lets its settings and hooks run commands, so this
        // only ever follows the person's click.
        self.untrusted = None;
        let result = self
            .git
            .clone()
            .and_then(|git| {
                bonsai_git::trust_folder(&git, folder).map_err(|e| e.to_string().into())
            })
            .and_then(|()| self.open_path(path, true, cx));
        self.message = result.err();
        cx.notify();
    }

    /// The Git folders of the open repositories, where lock files may be
    /// removed: each one's own, and for a linked worktree the shared one.
    fn git_dirs(&self, cx: &gpui_kit::App) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for tab in &self.tabs {
            let repository = tab.model.read(cx).repository();
            dirs.push(repository.git_dir().to_path_buf());
            dirs.push(repository.common_dir());
        }
        dirs
    }

    /// The open repository a lock file belongs to.
    fn lock_owner(&self, lock: &Path, cx: &gpui_kit::App) -> Option<Entity<RepositoryModel>> {
        self.tabs.iter().map(|tab| tab.model.clone()).find(|model| {
            let repository = model.read(cx).repository();
            lock.starts_with(repository.git_dir()) || lock.starts_with(repository.common_dir())
        })
    }

    /// Removes a lock file a stopped Git left (checking first that nothing
    /// is using it), then reads that repository again. `anyway` goes ahead
    /// although Bonsai couldn't rule out a Git working there.
    fn remove_lock(&mut self, lock: PathBuf, anyway: bool, cx: &mut Context<Self>) {
        let Some(owner) = self.lock_owner(&lock, cx) else {
            self.message = Some("That repository isn't open any more.".into());
            cx.notify();
            return;
        };
        // Bonsai's own Git may hold it: let that finish first.
        if let Some(running) = owner.read(cx).running() {
            self.message = Some(
                format!("Bonsai is still working in this repository ({running}). Try again when it's done.")
                    .into(),
            );
            cx.notify();
            return;
        }
        let repository = owner.read(cx).repository();
        let dirs = self.git_dirs(cx);
        let mut folders = vec![repository.git_dir().to_path_buf(), repository.common_dir()];
        folders.extend(repository.work_dir().map(Path::to_path_buf));
        let removing = lock.clone();
        let task = cx.background_spawn(async move {
            let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
            let folders: Vec<&Path> = folders.iter().map(PathBuf::as_path).collect();
            bonsai_git::remove_stale_lock(&removing, &dirs, &folders, anyway)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.lock_removed(lock, owner, result, cx);
            });
        })
        .detach();
    }

    fn lock_removed(
        &mut self,
        lock: PathBuf,
        owner: Entity<RepositoryModel>,
        result: bonsai_git::Result<bonsai_git::LockCheck>,
        cx: &mut Context<Self>,
    ) {
        let name = lock
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        match result {
            Ok(bonsai_git::LockCheck::Free) => {
                let shown = lock.display().to_string();
                if self.message.as_ref().is_some_and(|m| m.contains(&shown)) {
                    self.message = None;
                }
                self.toasts.update(cx, |toasts, cx| {
                    toasts.dismiss(&SharedString::from("workspace.lock"), cx);
                    toasts.push(
                        "workspace.done",
                        Notice::new(format!("Removed {name}"))
                            .description("Try again.")
                            .timeout(std::time::Duration::from_secs(8)),
                        cx,
                    );
                });
                owner.update(cx, RepositoryModel::refresh);
            }
            Ok(check) => {
                let description = if check == bonsai_git::LockCheck::GitRunning {
                    format!(
                        "Git is working in this repository, maybe a commit waiting for its editor. Remove {name} only if you know nothing there is busy."
                    )
                } else {
                    format!(
                        "Bonsai couldn't check whether anything is using {name}. Remove it only if no commit, editor or other Git app is busy in this repository."
                    )
                };
                let this = cx.entity().downgrade();
                self.toasts.update(cx, |toasts, cx| {
                    toasts.push(
                        "workspace.lock",
                        Notice::new(if check == bonsai_git::LockCheck::GitRunning {
                            "Git is running in this repository"
                        } else {
                            "Is anything using the lock file?"
                        })
                        .description(description)
                        .persistent()
                        .cancel("Keep It")
                        .action("Remove Anyway", move |_, cx| {
                            let lock = lock.clone();
                            let _ = this.update(cx, |this, cx| this.remove_lock(lock, true, cx));
                        }),
                        cx,
                    );
                });
            }
            Err(error) => self.message = Some(error.to_string().into()),
        }
        cx.notify();
    }

    /// Shows the current message, once, as a toast that stays until it is
    /// dismissed; dismissing it clears the message.
    fn show_message_toast(&mut self, cx: &mut Context<Self>) {
        if self.message == self.toasted {
            return;
        }
        self.toasted = self.message.clone();
        let Some(message) = self.message.clone() else {
            self.toasts.update(cx, |toasts, cx| {
                toasts.dismiss(&SharedString::from("workspace.message"), cx);
            });
            return;
        };
        let (title, description) = split_message(&message);
        // The full output is one click away, in Show Details.
        let mut lines: Vec<&str> = description
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if lines.len() > 3 {
            lines.truncate(3);
            lines.push("…");
        }
        // A failure Bonsai recognizes already says what happened and what to
        // do; Git's raw output stays in Activity.
        let recognized = {
            use bonsai_git::SyncFailure as F;
            [
                F::Rejected,
                F::StaleLease,
                F::NotIncluded,
                F::Diverged,
                F::NoUpstream,
                F::Conflicts,
                F::NoPushOptions,
                F::SubmodulesNotPushed,
            ]
            .iter()
            .any(|failure| message.starts_with(failure.message()))
        };
        let description = if recognized {
            // Only what's left of the explanation, which is its first line.
            split_message(message.lines().next().unwrap_or_default()).1
        } else {
            lines.join("\n")
        };
        let mut notice = Notice::new(title);
        if !description.is_empty() {
            notice = notice.description(description);
        }
        let mut notice = notice.persistent().cancel("Dismiss");
        let this = cx.entity().downgrade();
        let rejected = message.starts_with(bonsai_git::SyncFailure::Rejected.message());
        if rejected
            && let Some(sync) = self.active_sync()
            && let Some(remote) = sync.read(cx).unfetched_push_remote(cx)
        {
            // The branch is there already, from somewhere Bonsai hasn't
            // fetched: see it first.
            let sync = sync.downgrade();
            notice = notice.action(format!("Fetch {remote}"), move |_, cx| {
                let remote = remote.clone();
                let _ = sync.update(cx, |sync, cx| sync.fetch_remote(remote, cx));
            });
        } else if rejected
            && let Some(sync) = self.active_sync()
            && sync.read(cx).pushes_elsewhere(cx)
        {
            // Pulling comes from the upstream, which can't bring in what
            // the fork has; usually the branch was rebased since.
            let sync = sync.downgrade();
            notice = notice.action("Force Push with Lease…", move |window, cx| {
                let _ = sync.update(cx, |sync, cx| sync.confirm_force_push(window, cx));
            });
        } else if rejected && let Some(sync) = self.active_sync() {
            // Offer the fix itself; the full output stays in Activity.
            let sync = sync.downgrade();
            notice = notice.action("Pull and Push", move |_, cx| {
                let _ = sync.update(cx, SyncBar::pull_then_push);
            });
        } else if message.starts_with(bonsai_git::SyncFailure::NotIncluded.message())
            && let Some(sync) = self.active_sync()
            && sync.read(cx).overwrite_target(cx).is_some()
        {
            let sync = sync.downgrade();
            notice = notice.action("Overwrite…", move |window, cx| {
                let _ = sync.update(cx, |sync, cx| sync.confirm_overwrite(window, cx));
            });
        } else if message.starts_with(bonsai_git::SyncFailure::SubmodulesNotPushed.message())
            && let Some(sync) = self.active_sync()
            && sync.read(cx).can_push_current(cx)
        {
            let sync = sync.downgrade();
            notice = notice.action("Push Submodules First", move |_, cx| {
                let _ = sync.update(cx, SyncBar::push_submodules_first);
            });
        } else if message.starts_with(bonsai_git::SUBMODULE_PUSH_REFUSED)
            && let Some(sync) = self.active_sync()
            && sync.read(cx).can_push_current(cx)
        {
            let sync = sync.downgrade();
            notice = notice.action("Push Without Them", move |_, cx| {
                let _ = sync.update(cx, SyncBar::push_skipping_submodules);
            });
        } else if message.starts_with(bonsai_git::SyncFailure::NoPushOptions.message())
            && let Some(sync) = self.active_sync()
            && sync.read(cx).can_push_without_options()
        {
            let sync = sync.downgrade();
            notice = notice.action("Push Without Options", move |_, cx| {
                let _ = sync.update(cx, SyncBar::push_without_options);
            });
        } else if message.starts_with(bonsai_git::UNRELATED_HISTORIES)
            && let Some(refs) = self.active_refs()
            && refs.read(cx).can_merge_anyway()
        {
            let refs = refs.downgrade();
            notice = notice.action("Merge Anyway", move |_, cx| {
                let _ = refs.update(cx, RefsPanel::merge_anyway);
            });
        } else if let Some((_, folder, path)) = self
            .untrusted
            .clone()
            .filter(|(untrusted, ..)| *untrusted == message)
        {
            let this = this.clone();
            notice = notice.action("Trust and Open", move |_, cx| {
                let _ = this.update(cx, |this, cx| this.trust_and_open(&folder, &path, cx));
            });
        } else if let Some(lock) = {
            let dirs = self.git_dirs(cx);
            let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
            bonsai_git::lock_file_in(&message, &dirs)
        } {
            let age = bonsai_git::lock_age(&lock)
                .and_then(|age| std::time::SystemTime::now().checked_sub(age))
                .map_or_else(String::new, |at| {
                    format!(" It was made {}.", crate::activity_panel::ago(at))
                });
            notice = Notice::new("A lock file is in the way")
                .description(format!(
                    "Git makes {} while it works. This one may be left over from a Git that crashed.{age} If no commit, editor or other Git app is busy in this repository, remove it and try again.",
                    lock.display()
                ))
                .persistent()
                .cancel("Dismiss");
            let this = this.clone();
            notice = notice.action("Remove Lock File", move |_, cx| {
                let lock = lock.clone();
                let _ = this.update(cx, |this, cx| this.remove_lock(lock, false, cx));
            });
        } else if [
            bonsai_git::RemoteFailure::Network,
            bonsai_git::RemoteFailure::NotFound,
        ]
        .iter()
        .any(|failure| message.starts_with(failure.message()))
            || [
                "SSL certificate problem",
                "Could not resolve proxy",
                "Received HTTP code 407",
                "CONNECT tunnel failed",
                "Proxy CONNECT aborted",
                "returned error: 407",
                "server certificate verification failed",
                "certificate verify failed",
                "schannel",
            ]
            .iter()
            .any(|text| message.contains(text))
        {
            // Can't reach the remote: find out why.
            let this = this.clone();
            notice = notice.action("Check Connection", move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.sheet_request = Some(SheetRequest::Connection(None));
                    cx.notify();
                });
            });
        } else if self.message_details.as_ref() == Some(&message) {
            let this = this.clone();
            notice = notice.action("Show Details", move |_, cx| {
                let _ = this.update(cx, Self::show_message_details);
            });
        }
        let notice = notice.on_dismiss(move |_, cx| {
            let _ = this.update(cx, |this, cx| {
                if this.toasted == this.message {
                    this.message = None;
                    this.toasted = None;
                    cx.notify();
                }
            });
        });
        self.toasts.update(cx, |toasts, cx| {
            toasts.dismiss(&SharedString::from("workspace.message"), cx);
            toasts.push("workspace.message", notice, cx);
        });
    }

    // Rendering.

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx);
        let selected = self
            .tabs
            .get(self.active)
            .filter(|_| !self.welcome)
            .map_or_default(|tab| SharedString::from(tab.id.to_string()));
        let mut tabs = Tabs::new("workspace.tabs")
            .aria_label("Open repositories")
            .selected(selected)
            .on_change(cx.listener(|this, value: &SharedString, _, cx| {
                if let Some(index) = this
                    .tabs
                    .iter()
                    .position(|t| t.id.to_string() == value.as_ref())
                {
                    this.select_tab(index, cx);
                }
            }));
        let this = cx.entity().downgrade();
        for (index, tab) in self.tabs.iter().enumerate() {
            let id = tab.id;
            let menu_for = this.clone();
            tabs = tabs.item(
                Tab::new(("workspace.tab", id), id.to_string(), tab.title.clone())
                    .on_secondary_click(move |_, _, cx| {
                        let _ = menu_for.update(cx, |this, cx| {
                            let Some(index) = this.tabs.iter().position(|t| t.id == id) else {
                                return;
                            };
                            let items = this.tab_menu_items(index, cx);
                            this.tab_menu
                                .update(cx, |menu, cx| menu.set_items(items, cx));
                        });
                    })
                    .trailing(
                        Button::new(("workspace.tab.close", id))
                            .variant(ButtonVariant::Ghost)
                            .aria_label(format!("Close {}", tab.title))
                            .child(
                                lucide(LucideIcon::X)
                                    .size(px(12.))
                                    .text_color(theme.colors.muted_foreground),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(index) = this.tabs.iter().position(|t| t.id == id) {
                                    this.close_tab(index, cx);
                                }
                            })),
                    ),
            );
            let _ = index;
        }
        let tabs = context_menu(&self.tab_menu, "Tab actions", tabs);
        div()
            .flex()
            .items_center()
            .px(px(8.))
            .py(px(4.))
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.sidebar)
            .child(div().flex_1().min_w_0().child(tabs))
    }

    /// One of the sidebar's places, selected while `section` (or, for Tools,
    /// any tool's own view) is showing.
    fn nav_item(
        &self,
        id: &'static str,
        label: &'static str,
        icon: LucideIcon,
        section: Section,
        badge: Option<String>,
        cx: &Context<Self>,
    ) -> SidebarItem {
        let theme = UiTheme::read(cx);
        // Compare opened from a pull request stays under Pull Requests.
        let from_pull = self.compare_from_pull(cx).is_some();
        let selected = match section {
            Section::Tools => self.section.is_tool() && !from_pull,
            Section::PullRequests => self.section == section || from_pull,
            _ => self.section == section,
        };
        let color = if selected {
            theme.colors.primary
        } else {
            theme.colors.sidebar_foreground
        };
        SidebarItem::new(id, label)
            .icon(lucide(icon).size(px(16.)).text_color(color))
            .when_some(badge, |item, badge| item.trailing(sidebar_badge(badge, cx)))
            .selected(selected)
            .on_activate(cx.listener(move |this, _, _, cx| {
                this.set_section(section, cx);
                cx.notify();
            }))
    }

    fn render_sidebar(
        &self,
        snapshot: Option<&Snapshot>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let changes = snapshot.map_or(0, |s| s.changes.len());
        let host = snapshot.and_then(|s| {
            s.remotes.iter().find_map(|r| {
                r.fetch_url
                    .as_deref()
                    .and_then(bonsai_providers::hosted_repository)
                    .map(|(host, _)| host)
            })
        });
        let mut sidebar = Sidebar::new("workspace.sidebar", "Repository")
            .content_padding(px(8.))
            .child(self.nav_item(
                "workspace.section.changes",
                "Changes",
                LucideIcon::FilePen,
                Section::Changes,
                (changes > 0).then(|| changes.to_string()),
                cx,
            ))
            .child(self.nav_item(
                "workspace.section.history",
                "History",
                LucideIcon::GitGraph,
                Section::History,
                None,
                cx,
            ))
            .child(self.nav_item(
                "workspace.section.files",
                "Files",
                LucideIcon::FolderTree,
                Section::Files,
                None,
                cx,
            ));
        let hosted = host.is_some();
        if let Some(host) = host {
            {
                let unread = self
                    .inbox_view()
                    .map_or(0, |inbox| inbox.read(cx).unread_in_scope(cx));
                sidebar = sidebar
                    .child(
                        div()
                            .mt(px(10.))
                            .child(sidebar_group_label(host_label(&host), cx)),
                    )
                    .child(self.nav_item(
                        "workspace.section.pull-requests",
                        "Pull Requests",
                        LucideIcon::GitPullRequest,
                        Section::PullRequests,
                        None,
                        cx,
                    ))
                    .child(self.nav_item(
                        "workspace.section.issues",
                        "Issues",
                        LucideIcon::CircleDot,
                        Section::Issues,
                        None,
                        cx,
                    ))
                    .child(self.nav_item(
                        "workspace.section.runs",
                        "CI Runs",
                        LucideIcon::Workflow,
                        Section::Runs,
                        None,
                        cx,
                    ))
                    .child(self.nav_item(
                        "workspace.section.releases",
                        "Releases",
                        LucideIcon::Package,
                        Section::Releases,
                        None,
                        cx,
                    ))
                    .child(self.nav_item(
                        "workspace.section.inbox",
                        "Inbox",
                        LucideIcon::Inbox,
                        Section::Inbox,
                        (unread > 0).then(|| unread.to_string()),
                        cx,
                    ));
            }
        }
        sidebar = sidebar
            .child(div().mt(px(10.)).child(sidebar_group_label("More", cx)))
            .child(self.nav_item(
                "workspace.section.tools",
                "Tools",
                LucideIcon::LayoutGrid,
                Section::Tools,
                None,
                cx,
            ));
        // Without a hosted remote, the Inbox lists every account's.
        if !hosted
            && let Some(view) = self.everywhere_view()
            && view.read(cx).inbox().read(cx).has_accounts()
        {
            let unread = view.read(cx).inbox().read(cx).unread();
            sidebar = sidebar.child(self.nav_item(
                "workspace.section.inbox",
                "Inbox",
                LucideIcon::Inbox,
                Section::Inbox,
                (unread > 0).then(|| unread.to_string()),
                cx,
            ));
        }
        if let Some(tab) = self.tabs.get(self.active) {
            sidebar = sidebar.child(div().h(px(6.))).child(tab.refs.clone());
        }
        div().size_full().bg(c.sidebar).child(sidebar)
    }

    /// The host the current hosted page needs an account for, if any.
    fn account_needed(&self, snapshot: Option<&Snapshot>) -> Option<String> {
        if !matches!(
            self.section,
            Section::PullRequests
                | Section::Issues
                | Section::Runs
                | Section::Releases
                | Section::Inbox
        ) {
            return None;
        }
        // The hosted pages' own environment when they have one, so the
        // sign-in state matches what they read.
        let (path, store) = match &self.hosted_env {
            Some(env) => (env.accounts_path.clone(), env.store.clone()),
            None => (
                self.accounts_path(),
                std::sync::Arc::from(bonsai_keychain::default_store()),
            ),
        };
        let mut cache = self.connected.borrow_mut();
        let stale = cache
            .as_ref()
            .is_none_or(|(read, _)| read.elapsed() > Duration::from_secs(2));
        if stale {
            let accounts = Accounts::load(path, store);
            *cache = Some((Instant::now(), accounts.list().to_vec()));
        }
        let connected = cache.as_ref().map_or_default(|(_, list)| list.as_slice());
        if crate::http::replaying() {
            return None;
        }
        crate::hosted::account_needed(snapshot, connected)
    }

    /// One page for every hosted section while no account is connected:
    /// what signing in gives, and the button to do it.
    fn render_connect(&self, host: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let service = crate::hosted::service_name(host);
        let feature = |icon: LucideIcon, title: &'static str, body: &'static str| {
            div()
                .flex()
                .gap(px(10.))
                .child(lucide(icon).size(px(16.)).flex_none().text_color(c.primary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(div().text_xs().text_color(c.muted_foreground).child(body)),
                )
        };
        div()
            .id("workspace.connect")
            .size_full()
            .overflow_y_scroll()
            .bg(c.background)
            .child(
                div()
                    .w_full()
                    .max_w(px(560.))
                    .mx_auto()
                    .px(px(24.))
                    .pt(px(64.))
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(format!("Connect {service}")),
                            )
                            .child(div().text_sm().text_color(c.muted_foreground).child(format!(
                                "This repository lives on {host}. Sign in once and everything below works for every repository there."
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(14.))
                            .p(px(16.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(c.border)
                            .bg(c.card)
                            .child(feature(LucideIcon::GitPullRequest, "Pull requests", "Review, comment, approve and merge, with checks and conflicts at a glance."))
                            .child(feature(LucideIcon::CircleDot, "Issues", "Browse, file and close issues next to the code."))
                            .child(feature(LucideIcon::Workflow, "CI runs", "See why a build failed, rerun or cancel it."))
                            .child(feature(LucideIcon::Package, "Releases", "Publish a release from a tag, with notes and files."))
                            .child(feature(LucideIcon::Inbox, "Inbox", "Your notifications for this repository or from every account, marked read as you go.")),
                    )
                    .child(
                        div().flex().child(
                            Button::new("workspace.connect.accounts")
                                .label(format!("Connect {service}…"))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(commands::ManageAccounts), cx);
                                }),
                        ),
                    ),
            )
    }

    /// The pull request whose changes since your last review Compare is
    /// showing, when it is.
    fn compare_from_pull(&self, cx: &gpui_kit::App) -> Option<u64> {
        if self.section != Section::Compare {
            return None;
        }
        let compare = self.compare_view()?;
        compare.read(cx).since_review().map(|review| review.number)
    }

    /// The strip above a view opened from Tools: the way back, and which
    /// tool this is. Compare opened from a pull request leads back to it.
    fn render_tool_bar(
        &self,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let from_pull = self.compare_from_pull(cx);
        let (back, title): (SharedString, SharedString) = match from_pull {
            Some(number) => (
                format!("Pull request #{number}").into(),
                "Changes since your review".into(),
            ),
            None => ("Tools".into(), title.into()),
        };
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(34.))
            .px(px(10.))
            .border_b_1()
            .border_color(c.border)
            .bg(c.background)
            .text_sm()
            .child(
                div()
                    .id("workspace.tools.back")
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_color(c.muted_foreground)
                    .hover(|style| style.bg(c.accent).text_color(c.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // The pull request is still selected, on its Files.
                        let back = if from_pull.is_some() {
                            Section::PullRequests
                        } else {
                            Section::Tools
                        };
                        this.set_section(back, cx);
                        cx.notify();
                    }))
                    .child(
                        lucide(LucideIcon::ArrowLeft)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .child(back),
            )
            .child(
                lucide(LucideIcon::ChevronRight)
                    .size(px(12.))
                    .text_color(c.muted_foreground),
            )
            .child(div().font_weight(gpui_kit::FontWeight::MEDIUM).child(title))
    }

    fn render_list(
        &self,
        snapshot: Option<&Snapshot>,
        error: Option<SharedString>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let body = match (self.section, snapshot, error) {
            (_, None, Some(error)) => message_panel(
                LucideIcon::TriangleExclamationPoint,
                "Bonsai could not read this repository",
                error.clone(),
                cx,
            )
            .into_any_element(),
            (_, None, None) => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading the repository…")
                .into_any_element(),
            (Section::Changes, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.changes.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Activity, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.activity.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::History, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.history.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Files, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.files.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Compare, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.compare.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Insights, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.insights.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Reflog, Some(_), _) => match self.tabs.get(self.active) {
                Some(tab) => tab.reflog.clone().into_any_element(),
                None => div().into_any_element(),
            },
            (Section::PullRequests | Section::Issues, Some(_), _) => match self.hosted_view() {
                Some(view) => view.into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Runs, Some(_), _) => match self.runs_view() {
                Some(view) => view.into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Releases, Some(_), _) => match self.releases_view() {
                Some(view) => view.into_any_element(),
                None => div().into_any_element(),
            },
            (Section::Tools, Some(snapshot), _) => {
                let hosted = snapshot.remotes.iter().any(|r| {
                    r.fetch_url
                        .as_deref()
                        .and_then(bonsai_providers::hosted_repository)
                        .is_some()
                });
                let name = self
                    .tabs
                    .get(self.active)
                    .map_or_default(|tab| tab.title.clone());
                let hidden = hidden_commands(snapshot, cx);
                tools_hub::render(name, hosted, &hidden, cx).into_any_element()
            }
            (Section::Inbox, Some(_), _) => match self.inbox_view() {
                Some(view) => view.into_any_element(),
                None => div().into_any_element(),
            },
        };
        // The Changes view scrolls its own virtualized list.
        div()
            .id("workspace.list")
            .size_full()
            .bg(c.background)
            .child(body)
    }

    fn render_detail(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx);
        div()
            .size_full()
            .border_l_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .map(|this| match self.hosted_view() {
                Some(view) => this.child(HostedView::render_detail(&view, window, cx)),
                None if self.section == Section::Insights => match self.tabs.get(self.active) {
                    Some(tab) => this.child(InsightsView::render_detail(&tab.insights, cx)),
                    None => this,
                },
                None if self.section == Section::Runs => match self.runs_view() {
                    Some(runs) => this.child(RunsView::render_detail(&runs, cx)),
                    None => this,
                },
                None if self.section == Section::Releases => match self.releases_view() {
                    Some(releases) => this.child(ReleasesView::render_detail(&releases, cx)),
                    None => this,
                },
                None if self.section == Section::Inbox => match self.inbox_view() {
                    Some(inbox) => this.child(InboxView::render_detail(&inbox, cx)),
                    None => this,
                },
                None if self.section == Section::Files => match self.tabs.get(self.active) {
                    Some(tab) => this.child(FilesView::render_detail(&tab.files, cx)),
                    None => this,
                },
                None => match self.tabs.get(self.active) {
                    Some(tab)
                        if self.section == Section::Changes && tab.conflict.read(cx).is_shown() =>
                    {
                        this.child(tab.conflict.clone())
                    }
                    Some(tab) => this.child(tab.diff.clone()),
                    None => this,
                },
            })
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let available = self.git.is_ok();
        let tile = |id: &'static str,
                    icon: LucideIcon,
                    title: &'static str,
                    description: &'static str,
                    keys: &'static str| {
            div()
                .id(id)
                .flex_1()
                .min_w(px(160.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(14.))
                .rounded(px(10.))
                .border_1()
                .border_color(c.border)
                .bg(c.background)
                .when(available, |this| {
                    this.cursor_pointer()
                        .hover(|this| this.bg(c.muted).border_color(c.input))
                })
                .when(!available, |this| this.opacity(0.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .size(px(32.))
                                .rounded(px(8.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(c.primary.opacity(0.1))
                                .child(lucide(icon).size(px(17.)).text_color(c.primary)),
                        )
                        .child(Kbd::shortcut(keys)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(description),
                        ),
                )
        };
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .child(
                tile(
                    "welcome.open",
                    LucideIcon::FolderOpen,
                    "Open Repository",
                    "A Git folder on this Mac",
                    "secondary-o",
                )
                .when(available, |this| {
                    this.on_click(cx.listener(|this, _, _, cx| this.prompt_open(cx)))
                }),
            )
            .child(
                tile(
                    "welcome.clone",
                    LucideIcon::Download,
                    "Clone",
                    "From GitHub, GitLab or any URL",
                    "secondary-shift-o",
                )
                .when(available, |this| {
                    this.on_click(
                        cx.listener(|this, _, window, cx| this.show_clone(None, window, cx)),
                    )
                }),
            )
            .child(
                tile(
                    "welcome.new",
                    LucideIcon::FolderPlus,
                    "New Repository",
                    "Start one in a new folder",
                    "secondary-n",
                )
                .when(available, |this| {
                    this.on_click(cx.listener(|this, _, window, cx| this.show_new_repo(window, cx)))
                }),
            );
        let pinned = self.session.pinned.clone();
        let recents: Vec<PathBuf> = self.session.unpinned_recents().cloned().collect();
        let mut pinned_list = div().flex().flex_col().gap(px(2.));
        let mut list = div().flex().flex_col().gap(px(2.));
        let rows = pinned
            .iter()
            .map(|path| (path, true))
            .chain(recents.iter().map(|path| (path, false)));
        for (index, (path, is_pinned)) in rows.enumerate() {
            let missing = !path.exists();
            let open_path = path.clone();
            let forget_path = path.clone();
            let pin_path = path.clone();
            let name = tab_title(path);
            let row = div()
                .id(("welcome.recent", index))
                .group("recent")
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.radius.md)
                .cursor_pointer()
                .hover(|this| this.bg(c.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.open_recent(&open_path, cx)))
                .child(
                    lucide(if missing {
                        LucideIcon::FolderX
                    } else {
                        LucideIcon::FolderGit2
                    })
                    .size(px(16.))
                    .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_sm()
                                .when(missing, |this| this.text_color(c.muted_foreground))
                                .child(name),
                        )
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(c.muted_foreground)
                                .child(if missing {
                                    format!("Missing · {}", path.display())
                                } else {
                                    path.display().to_string()
                                }),
                        ),
                )
                .when_some(
                    self.recent_summaries.get(path).filter(|_| !missing),
                    |this, summary| this.child(recent_summary(summary, c)),
                )
                .child(
                    div()
                        .id(("welcome.recent.pin", index))
                        .tooltip(move |_, cx| {
                            crate::ui::tooltip::text_tooltip(
                                if is_pinned { "Unpin" } else { "Pin to Top" }.into(),
                                cx,
                            )
                        })
                        .child(
                            Button::new(("welcome.recent.pin.button", index))
                                .variant(ButtonVariant::Ghost)
                                .aria_label(if is_pinned {
                                    format!("Unpin {}", path.display())
                                } else {
                                    format!("Pin {} to the top", path.display())
                                })
                                .child(
                                    lucide(if is_pinned {
                                        LucideIcon::PinOff
                                    } else {
                                        LucideIcon::Pin
                                    })
                                    .size(px(12.))
                                    .text_color(c.muted_foreground),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_pin(&pin_path, cx);
                                })),
                        ),
                )
                .child(
                    Button::new(("welcome.recent.remove", index))
                        .variant(ButtonVariant::Ghost)
                        .aria_label(format!("Remove {} from Recent", path.display()))
                        .child(
                            lucide(LucideIcon::X)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.forget_recent(&forget_path, cx);
                        })),
                );
            if is_pinned {
                pinned_list = pinned_list.child(row);
            } else {
                list = list.child(row);
            }
        }
        let header = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(
                img(bonsai_mark(theme.mode))
                    .size(px(52.))
                    .flex_none()
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Welcome to Bonsai"),
                    )
                    .child(div().text_sm().text_color(c.muted_foreground).child(match &self.git {
                        Ok(_) => SharedString::from(
                            "Open a repository on this Mac, clone one from any Git server, or start a new one.",
                        ),
                        Err(error) => error.clone(),
                    })),
            );
        div()
            .id("welcome")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .justify_center()
            // The column takes its content's height, not the window's, so
            // a long Recent list scrolls instead of running off the bottom.
            .items_start()
            .child(
                div()
                    .w_full()
                    .max_w(px(640.))
                    .px(px(24.))
                    .py(px(64.))
                    .flex()
                    .flex_col()
                    .gap(px(28.))
                    .child(header)
                    .when(!pinned.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(c.muted_foreground)
                                        .child("Pinned"),
                                )
                                .child(
                                    div()
                                        .p(px(4.))
                                        .rounded(px(10.))
                                        .border_1()
                                        .border_color(c.border)
                                        .child(pinned_list),
                                ),
                        )
                    })
                    .when(!recents.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(c.muted_foreground)
                                                .child("Recent"),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap(px(4.))
                                                .child(
                                                    Button::new("welcome.recent.fetch-all")
                                                        .variant(ButtonVariant::Ghost)
                                                        .label(if self.fetch_all.is_some() {
                                                            "Stop Fetching"
                                                        } else {
                                                            "Fetch All"
                                                        })
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.fetch_all(cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("welcome.recent.clear")
                                                        .variant(ButtonVariant::Ghost)
                                                        .label("Clear")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.session.recents.clear();
                                                            this.save_session();
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .p(px(4.))
                                        .rounded(px(10.))
                                        .border_1()
                                        .border_color(c.border)
                                        .child(list),
                                ),
                        )
                    })
                    .child(actions)
                    .when_some(
                        self.welcome_inbox()
                            .filter(|view| view.read(cx).inbox().read(cx).has_accounts()),
                        gpui_kit::ParentElement::child,
                    )
                    .when_some(
                        self.remote_browser().cloned(),
                        gpui_kit::ParentElement::child,
                    )
                    .child(welcome_highlights(c, cx.platform_info().os))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::ArrowDownToLine)
                                    .size(px(13.))
                                    .text_color(c.muted_foreground),
                            )
                            .child("You can also drop a repository folder onto this window."),
                    ),
            )
    }

    fn render_clone(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let content = self.clone.clone();
        let popup = dialog_popup("workspace.clone.popup", "Clone Repository", cx)
            .max_w(px(520.))
            .when_some(content.clone(), gpui_kit::ParentElement::child);
        let cancel_target = content;
        dialog("workspace.clone", &self.clone_handle, popup, window, cx).on_cancel(
            move |_, _, cx| {
                // Escape stops a running clone first, and closes on the next press.
                match &cancel_target {
                    Some(dialog) if dialog.read(cx).is_running() => {
                        dialog.update(cx, CloneDialog::cancel);
                        false
                    }
                    _ => true,
                }
            },
        )
    }

    fn render_new_repo(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("workspace.new-repo.popup", "New Repository", cx)
            .max_w(px(520.))
            .when_some(self.new_repo.clone(), gpui_kit::ParentElement::child);
        dialog(
            "workspace.new-repo",
            &self.new_repo_handle,
            popup,
            window,
            cx,
        )
    }

    fn render_palette(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let handle = self.palette.clone();
        let workspace = cx.entity().downgrade();
        let key = SharedString::from(format!(
            "workspace.palette.state.{}",
            self.palette_generation
        ));
        let suggestions = self.palette_suggestions.clone();
        let hidden = self.palette_hidden.clone();
        let aliases = self.palette_aliases.clone();
        // Custom commands run in the open repository.
        let open = !self.welcome && self.active_model().is_some();
        dialog_with(
            "workspace.palette",
            &self.palette,
            move |window, cx| {
                let state = window.use_keyed_state(key.clone(), cx, |window, cx| {
                    let mut items = palette::items(&suggestions, &hidden);
                    if open {
                        items.extend(palette::custom_items(
                            &crate::settings::get(cx).custom_commands,
                        ));
                        items.extend(palette::alias_items(&aliases));
                    }
                    let state = cx.new(|cx| CommandState::new(items, window, cx));
                    let handle = handle.clone();
                    let workspace = workspace.clone();
                    let subscription = cx.subscribe_in(
                        &state,
                        window,
                        move |_, _, event, window, cx| match event {
                            CommandEvent::Confirm(id) => {
                                handle.close(window, cx);
                                if let Some(name) = id.strip_prefix(palette::ALIAS) {
                                    let name = name.to_owned();
                                    if let Some(workspace) = workspace.upgrade() {
                                        // As for commands: the palette's
                                        // focus goes back to the workspace
                                        // first, then the dialog takes it.
                                        let focus = workspace.read(cx).focus.clone();
                                        window.focus(&focus, cx);
                                        window.on_next_frame(move |window, cx| {
                                            workspace.update(cx, |workspace, cx| {
                                                workspace.show_run_alias(&name, window, cx);
                                            });
                                        });
                                    }
                                } else if let Some(index) = id
                                    .strip_prefix(palette::CUSTOM)
                                    .and_then(|i| i.parse::<usize>().ok())
                                {
                                    let command = crate::settings::get(cx)
                                        .custom_commands
                                        .get(index)
                                        .cloned();
                                    let model = workspace
                                        .upgrade()
                                        .and_then(|w| w.read(cx).active_model().cloned());
                                    if let Some(workspace) = workspace.upgrade() {
                                        let focus = workspace.read(cx).focus.clone();
                                        window.focus(&focus, cx);
                                    }
                                    if let (Some(command), Some(model)) = (command, model) {
                                        crate::custom_commands::run_in(
                                            &model,
                                            command,
                                            crate::custom_commands::CommandSubject::Repository,
                                            cx,
                                        );
                                    }
                                } else if let Some(command) =
                                    commands::find(palette::command_id(id))
                                {
                                    if let Some(workspace) = workspace.upgrade() {
                                        let focus = workspace.read(cx).focus.clone();
                                        window.focus(&focus, cx);
                                    }
                                    window.dispatch_action((command.action)(), cx);
                                }
                            }
                            CommandEvent::Cancel => handle.close(window, cx),
                            CommandEvent::Query(_) => {}
                        },
                    );
                    (state, subscription)
                });
                let state = state.read(cx).0.clone();
                state.update(cx, |state, cx| state.focus(window, cx));
                // The input border, a step lighter than the surface border,
                // keeps the palette apart from the overlay in dark mode.
                command_dialog_popup("workspace.palette.popup", &state, cx)
                    .border_color(UiTheme::read(cx).colors.input)
            },
            window,
            cx,
        )
    }
}

fn message_panel(
    icon: LucideIcon,
    title: &'static str,
    description: SharedString,
    cx: &Context<Workspace>,
) -> impl IntoElement {
    let theme = UiTheme::read(cx);
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.))
        .child(
            Empty::new().w_full().max_w(px(360.)).header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(
                                lucide(icon)
                                    .size(px(16.))
                                    .text_color(theme.colors.foreground),
                            ),
                    )
                    .title(EmptyTitle::new().child(title))
                    .description(EmptyDescription::new().child(description)),
            ),
        )
}

/// The toast for a finished operation: one that can be undone or redone
/// offers it, and others worth confirming, such as a push, say they're done.
/// The title says what happened, and the shortcut goes on the same line,
/// since the button under it already says Undo.
fn finished_notice(
    name: &str,
    undo: &UndoNote,
    model: &Entity<RepositoryModel>,
    cx: &gpui_kit::App,
) -> Option<Notice> {
    let weak = model.downgrade();
    let (label, hint): (&str, &str) = match undo {
        UndoNote::Undoable => ("Undo", "Undo with ⌘Z"),
        UndoNote::Redoable => ("Redo", "Redo with ⇧⌘Z"),
        UndoNote::None => {
            return success_title(name).map(|title| {
                Notice::new(past_tense(&title)).timeout(std::time::Duration::from_secs(3))
            });
        }
    };
    let redo = *undo == UndoNote::Redoable;
    let notice = match commit_notice(name, model, hint, cx) {
        Some((title, description)) => Notice::new(title).description(description),
        None => Notice::new(with_hint(&past_tense(name), hint)),
    };
    Some(
        notice
            .timeout(std::time::Duration::from_secs(6))
            .action(label, move |_, cx| {
                let _ = weak.update(
                    cx,
                    |model, cx| {
                        if redo { model.redo(cx) } else { model.undo(cx) }
                    },
                );
            }),
    )
}

/// "Moved 2 commits onto main · Undo with ⌘Z". A title that is already a
/// whole sentence, with what to do next, stands alone.
#[must_use]
pub fn with_hint(title: &str, hint: &str) -> String {
    if title.ends_with('.') {
        title.to_owned()
    } else {
        format!("{title} · {hint}")
    }
}

/// Says where a commit went and which it is, instead of "Commit · Done".
fn commit_notice(
    name: &str,
    model: &Entity<RepositoryModel>,
    hint: &str,
    cx: &gpui_kit::App,
) -> Option<(String, String)> {
    let verb = match name {
        "Commit" => "Committed",
        "Amend commit" => "Amended the last commit",
        _ => return None,
    };
    let bonsai_git::Head::Branch {
        name: branch,
        oid: Some(oid),
    } = &model.read(cx).snapshot()?.head
    else {
        return None;
    };
    Some((
        format!("{verb} to {branch}"),
        format!("{} · {hint}", oid.short()),
    ))
}

/// The toast for a finished operation worth confirming, such as a push; the
/// small, frequent ones (staging) show nothing.
#[must_use]
pub fn success_title(operation: &str) -> Option<String> {
    const CONFIRMED: [&str; 17] = [
        "Run",
        "Test",
        "Export",
        "Split",
        "Save",
        "Fetch",
        "Pull",
        "Push",
        "Commit",
        "Amend",
        "Switch",
        "Merge",
        "Rebase",
        "Cherry-pick",
        "Revert",
        "Stash",
        "Create",
    ];
    CONFIRMED
        .iter()
        .any(|prefix| operation.starts_with(prefix))
        .then(|| operation.to_owned())
}

/// "Push main to origin" as "Pushed main to origin": a finished operation
/// says what happened, so it needs no "Done." under it.
#[must_use]
pub fn past_tense(operation: &str) -> String {
    const VERBS: &[(&str, &str)] = &[
        ("Run", "Ran"),
        ("Export", "Exported"),
        ("Save", "Saved"),
        ("Split", "Split"),
        ("Create", "Created"),
        ("Delete", "Deleted"),
        ("Rename", "Renamed"),
        ("Switch", "Switched"),
        ("Merge", "Merged"),
        ("Rebase", "Rebased"),
        ("Cherry-pick", "Cherry-picked"),
        ("Revert", "Reverted"),
        ("Discard", "Discarded"),
        ("Download", "Downloaded"),
        ("Copy", "Copied"),
        ("Stash", "Stashed"),
        ("Apply", "Applied"),
        ("Restore", "Restored"),
        ("Remove", "Removed"),
        ("Change", "Changed"),
        ("Test", "Tested"),
        ("Drop", "Dropped"),
        ("Move", "Moved"),
        ("Sign", "Signed"),
        ("Skip", "Skipped"),
        ("Reset", "Reset"),
        ("Fetch all remotes", "Fetched all remotes"),
        ("Fetch", "Fetched"),
        ("Pull", "Pulled"),
        ("Push", "Pushed"),
        ("Publish", "Published"),
        ("Force push", "Force pushed"),
        ("Get", "Got"),
        ("Send", "Sent"),
    ];
    // Applying without committing leaves work to do, so say what's next.
    if let Some(what) = operation.strip_prefix("Apply the changes of ") {
        return format!("Changes from {what} are staged. Edit them, then commit.");
    }
    VERBS
        .iter()
        .find_map(|(verb, done)| {
            let rest = operation.strip_prefix(verb)?;
            (rest.is_empty() || rest.starts_with(' ')).then(|| format!("{done}{rest}"))
        })
        .unwrap_or_else(|| operation.to_owned())
}

/// Splits an error into a short title (its first line, or first sentence)
/// and the rest.
#[must_use]
pub fn split_message(message: &str) -> (String, String) {
    let message = message.trim();
    let (first, rest) = message.split_once('\n').unwrap_or((message, ""));
    if first.chars().count() <= 90 {
        return (first.to_owned(), rest.trim().to_owned());
    }
    match first.find(". ") {
        Some(end) if end < 90 => (
            first[..=end].to_owned(),
            format!("{}\n{rest}", first[end + 2..].trim())
                .trim()
                .to_owned(),
        ),
        _ => (first.to_owned(), rest.trim().to_owned()),
    }
}

/// The sidebar heading for a hosting service's places, by its host.
/// Commands that don't apply to the repository's host: New Issue where it
/// has no issue tracker.
fn hidden_commands(snapshot: &Snapshot, cx: &gpui_kit::App) -> Vec<&'static str> {
    match crate::web::repository_web(snapshot, cx) {
        Some(web) if !crate::accounts::has_issues(web.kind) => vec!["repository.new-issue"],
        _ => Vec::new(),
    }
}

fn host_label(host: &str) -> SharedString {
    match host {
        "github.com" => "GitHub".into(),
        "gitlab.com" => "GitLab".into(),
        "bitbucket.org" => "Bitbucket".into(),
        "codeberg.org" => "Codeberg".into(),
        "dev.azure.com" => "Azure DevOps".into(),
        other => SharedString::from(other.to_owned()),
    }
}

fn tab_title(root: &Path) -> SharedString {
    root.file_name()
        .map_or_else(|| root.to_string_lossy(), |name| name.to_string_lossy())
        .into_owned()
        .into()
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((model, request)) = self.rebase_request.take() {
            self.show_rebase(model, request, window, cx);
        }
        match self.sheet_request.take() {
            Some(SheetRequest::Accounts) => self.show_accounts(window, cx),
            Some(SheetRequest::CleanUp) => self.show_clean_up(window, cx),
            Some(SheetRequest::CreatePull) => self.show_create_pull(window, cx),
            Some(SheetRequest::NewIssue) => self.show_new_issue(window, cx),
            Some(SheetRequest::Connection(remote)) => self.show_connection(remote, window, cx),
            Some(SheetRequest::PatchSeries(commits)) => self.show_series(commits, window, cx),
            Some(SheetRequest::SinceLastLook(remote_branch)) => {
                self.show_since_last_look(Some(remote_branch), window, cx);
            }
            None => {}
        }
        self.sync_hosted_shown(cx);
        self.refocus_left_hosted(window, cx);
        if !self.welcome {
            self.ensure_hosted(cx);
        }
        self.focus_shown_list(window, cx);
        if self.welcome || self.tabs.is_empty() {
            self.ensure_remote_browser(window, cx);
        }
        if let Some(path) = self.purge_requested.take() {
            self.show_purge(Some(path), window, cx);
        }
        if let Some(tag) = self.release_requested.take() {
            self.show_release(tag, window, cx);
        }
        if let Some(release) = self.release_edit_requested.take() {
            self.show_release_edit(release, window, cx);
        }
        self.show_message_toast(cx);
        let title_bar = self.render_title_bar(window, cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let model = self.active_model().cloned().filter(|_| !self.welcome);
        let bisect_bar = model.as_ref().and_then(|_| {
            self.tabs
                .get(self.active)
                .map(|tab| tab.bisect.clone())
                .filter(|bar| bar.read(cx).state().is_some())
        });
        if model.is_none() {
            self.load_recent_summaries(cx);
        }
        if model.is_none() || self.section == Section::Inbox {
            self.scan_inbox_clones(cx);
        }
        // Whether the section's list gives way to something else: the
        // repository isn't read yet, or its host needs an account.
        let mut list_undrawn = false;
        let body = match model {
            None => self.render_welcome(cx).into_any_element(),
            Some(model) => {
                let model = model.read(cx);
                let snapshot = model.snapshot();
                let error = model.snapshot_error().cloned();
                // Changes with nothing to show needs no diff pane: its clean
                // state fills the window instead.
                let clean = self.section == Section::Changes
                    && snapshot.is_some_and(|s| s.changes.is_empty() && s.operation.is_none());
                // Everywhere needs no account for this repository's host.
                let everywhere = self.section == Section::Inbox
                    && self
                        .inbox_view()
                        .is_some_and(|inbox| inbox.read(cx).scope() == InboxScope::Everywhere);
                let needed = if everywhere {
                    None
                } else {
                    self.account_needed(snapshot)
                };
                let signed_out = needed.is_some();
                let loaded = snapshot.is_some();
                list_undrawn = signed_out || !loaded;
                let activity = (matches!(self.section, Section::Activity | Section::Tools)
                    && loaded)
                    || clean
                    || signed_out;
                // Built while the snapshot is borrowed from the model, which
                // ends before the views below that need the context mutably.
                let sidebar = self
                    .session
                    .sidebar_open
                    .then(|| self.render_sidebar(snapshot, cx));
                let list = match &needed {
                    Some(host) => self.render_connect(host, cx).into_any_element(),
                    None => self.render_list(snapshot, error, cx).into_any_element(),
                };
                let detail = self.render_detail(window, cx);
                // The activity log lays out its own list and detail.
                let panes = if activity {
                    div().size_full().child(list).into_any_element()
                } else {
                    Resizable::new(
                        "workspace.list-split",
                        "Resize list and detail",
                        px(self.session.list_width),
                    )
                    .first(list)
                    .second(detail)
                    .first_limits(PaneLimits::new(px(280.), px(1400.)))
                    .second_limits(PaneLimits::new(px(320.), px(2000.)))
                    .on_resize(cx.listener(|this, width: &gpui_kit::Pixels, _, cx| {
                        this.session.list_width = f32::from(*width);
                        this.save_session();
                        cx.notify();
                    }))
                    .into_any_element()
                };
                let panes = match self.section.tool_title() {
                    Some(title) if loaded => div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(self.render_tool_bar(title, cx))
                        .child(div().flex_1().min_h_0().child(panes))
                        .into_any_element(),
                    _ => panes,
                };
                if let Some(sidebar) = sidebar {
                    Resizable::new(
                        "workspace.sidebar-split",
                        "Resize sidebar",
                        px(self.session.sidebar_width),
                    )
                    .first(sidebar)
                    .second(panes)
                    .first_limits(PaneLimits::new(px(180.), px(480.)))
                    .second_limits(PaneLimits::new(px(600.), px(4000.)))
                    .on_resize(cx.listener(|this, width: &gpui_kit::Pixels, _, cx| {
                        this.session.sidebar_width = f32::from(*width);
                        this.save_session();
                        cx.notify();
                    }))
                    .into_any_element()
                } else {
                    panes.into_any_element()
                }
            }
        };

        // A hosted screen's list that had the keyboard and isn't drawn
        // gives it back: GPUI drops the app's commands otherwise.
        if list_undrawn && self.hosted_list_focused(window, cx) {
            window.focus(&self.focus, cx);
        }

        div()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .capture_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    // ⌘F finds in an open CI job log, wherever the focus is,
                    // before a list takes the letter to select by name.
                    let keys = &event.keystroke;
                    if this.section == Section::Runs
                        && keys.key == "f"
                        && keys.modifiers.secondary(cx)
                        && !keys.modifiers.shift
                        && !keys.modifiers.alt
                        // Not from a dialog over the view, such as the
                        // command palette.
                        && !window.context_stack().iter().any(|c| c.contains("Dialog"))
                        && let Some(runs) = this.runs_view()
                        && runs.update(cx, |runs, cx| runs.find_in_log(window, cx))
                    {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_action(cx.listener(Self::on_open))
            .on_action(cx.listener(Self::on_new))
            .on_action(cx.listener(Self::on_clone))
            .on_action(cx.listener(Self::on_welcome))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.open_paths(paths.paths(), cx);
            }))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_previous_tab))
            .on_action(cx.listener(Self::on_palette))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_changes))
            .on_action(cx.listener(Self::on_history))
            .on_action(cx.listener(Self::on_files))
            .on_action(cx.listener(Self::on_reflog))
            .on_action(cx.listener(Self::on_insights))
            .on_action(cx.listener(Self::on_tools))
            .on_action(cx.listener(Self::on_compare))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_repo_settings))
            .on_action(cx.listener(Self::on_git_settings))
            .on_action(cx.listener(Self::on_check_connection))
            .on_action(cx.listener(Self::on_clean_up))
            .on_action(cx.listener(Self::on_remove_ignored))
            .on_action(cx.listener(Self::on_restore_deleted))
            .on_action(cx.listener(Self::on_lost_files))
            .on_action(cx.listener(Self::on_local_history))
            .on_action(cx.listener(Self::on_learn_resolutions))
            .on_action(cx.listener(Self::on_readable_diffs))
            .on_action(cx.listener(Self::on_conflict_forecast))
            .on_action(cx.listener(Self::on_export_rules))
            .on_action(cx.listener(Self::on_prepare_offline))
            .on_action(cx.listener(Self::on_test_commits))
            .on_action(cx.listener(Self::on_find_duplicates))
            .on_action(cx.listener(Self::on_only_here))
            .on_action(cx.listener(Self::on_branch_versions))
            .on_action(cx.listener(Self::on_since_last_look))
            .on_action(cx.listener(Self::on_check_hooks))
            .on_action(cx.listener(Self::on_optimize))
            .on_action(cx.listener(Self::on_check))
            .on_action(cx.listener(Self::on_git_flow))
            .on_action(cx.listener(Self::on_apply_patch))
            .on_action(cx.listener(Self::on_save_bundle))
            .on_action(cx.listener(Self::on_save_bundle_since))
            .on_action(cx.listener(Self::on_anonymized_copy))
            .on_action(cx.listener(Self::on_request_pull))
            .on_action(cx.listener(Self::on_review_resolution))
            .on_action(cx.listener(Self::on_fetch_all))
            .on_action(cx.listener(Self::on_fetch_bundle))
            .on_action(cx.listener(Self::on_split_folder))
            .on_action(cx.listener(Self::on_show_last_pull))
            .on_action(cx.listener(Self::on_sync_tags))
            .on_action(cx.listener(Self::on_subtrees))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(Self::on_commit))
            .on_action(cx.listener(Self::on_commit_and_push))
            .on_action(cx.listener(Self::on_absorb_staged))
            .on_action(cx.listener(Self::on_fetch))
            .on_action(cx.listener(Self::on_pull))
            .on_action(cx.listener(Self::on_push))
            .on_action(cx.listener(Self::on_purge))
            .on_action(cx.listener(Self::on_fix_authors))
            .on_action(cx.listener(Self::on_move_into_lfs))
            .on_action(cx.listener(Self::on_scan_history))
            .on_action(cx.listener(Self::on_start_bisect))
            .on_action(cx.listener(Self::on_add_submodule))
            .on_action(cx.listener(Self::on_stash))
            .on_action(cx.listener(Self::on_activity))
            .on_action(cx.listener(Self::on_pull_requests))
            .on_action(cx.listener(Self::on_issues))
            .on_action(cx.listener(Self::on_runs))
            .on_action(cx.listener(Self::on_releases))
            .on_action(cx.listener(Self::on_inbox))
            .on_action(cx.listener(Self::on_accounts))
            .on_action(cx.listener(Self::on_settings))
            .on_action(cx.listener(Self::on_terminal))
            .on_action(cx.listener(Self::on_open_web))
            .on_action(cx.listener(Self::on_publish))
            .on_action(cx.listener(Self::on_create_pull_request))
            .on_action(cx.listener(Self::on_new_issue))
            .on_action(cx.listener(Self::on_fork))
            .on_action(cx.listener(Self::on_switch_branch))
            .on_action(cx.listener(Self::on_switch_to_previous_branch))
            .on_action(cx.listener(Self::on_go_to_file))
            .on_action(cx.listener(Self::on_new_branch))
            .on_action(cx.listener(Self::on_about))
            .on_action(cx.listener(Self::on_check_updates))
            .on_action(cx.listener(Self::on_shortcuts))
            .on_action(cx.listener(Self::on_release_notes))
            .on_action(cx.listener(Self::on_minimize))
            .on_action(cx.listener(Self::on_zoom))
            .on_action(cx.listener(Self::on_full_screen))
            .on_action(cx.listener(Self::on_reveal))
            .on_action(cx.listener(Self::on_open_editor))
            .on_action(cx.listener(Self::on_copy_path))
            .on_action(cx.listener(Self::on_open_recent))
            .on_action(cx.listener(Self::on_clear_recents))
            .size_full()
            .flex()
            .flex_col()
            .bg(c.background)
            .text_color(c.foreground)
            .font_family(theme.fonts.body.clone())
            .child(title_bar)
            .when(self.tabs.len() > 1, |this| this.child(self.render_tabs(cx)))
            .children(bisect_bar)
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_palette(window, cx))
            .child(self.render_clone(window, cx))
            .child(self.render_new_repo(window, cx))
            .child(self.render_purge(window, cx))
            .child(self.render_authors(window, cx))
            .child(self.render_lfs(window, cx))
            .child(self.render_rebase(window, cx))
            .child(self.render_accounts(window, cx))
            .child(self.render_settings(window, cx))
            .child(self.render_repo_settings(window, cx))
            .child(self.render_git_settings(window, cx))
            .child(self.render_connection(window, cx))
            .child(self.render_series(window, cx))
            .child(self.render_clean_up(window, cx))
            .child(self.render_remove_ignored(window, cx))
            .child(self.render_restore_deleted(window, cx))
            .child(self.render_lost_files(window, cx))
            .child(self.render_local_history(window, cx))
            .child(self.render_learn_resolutions(window, cx))
            .child(self.render_readable_diffs(window, cx))
            .child(self.render_conflict_forecast(window, cx))
            .child(self.render_export_rules(window, cx))
            .child(self.render_offline(window, cx))
            .child(self.render_test_commits(window, cx))
            .child(self.render_duplicates(window, cx))
            .child(self.render_run_alias(window, cx))
            .child(self.render_hook_doctor(window, cx))
            .child(self.render_only_here(window, cx))
            .child(self.render_branch_versions(window, cx))
            .child(self.render_optimize(window, cx))
            .child(self.render_check(window, cx))
            .child(self.render_git_flow(window, cx))
            .child(self.render_publish(window, cx))
            .child(self.render_create_pull(window, cx))
            .child(self.render_new_issue(window, cx))
            .child(self.render_release(window, cx))
            .child(self.render_branch_picker(window, cx))
            .child(self.render_file_picker(window, cx))
            .child(self.render_app_sheet(window, cx))
            .child(self.toasts.clone())
    }
}

#[cfg(test)]
mod tests;

/// The Bonsai logo for the Welcome screen, drawn for the theme's mode.
pub(crate) fn bonsai_mark(mode: ThemeMode) -> Arc<Image> {
    static LIGHT: LazyLock<Arc<Image>> = LazyLock::new(|| {
        let svg = include_bytes!("../../../../Assets/Brand/bonsai-mark.svg");
        Arc::new(Image::from_bytes(ImageFormat::Svg, svg.to_vec()))
    });
    static DARK: LazyLock<Arc<Image>> = LazyLock::new(|| {
        let svg = include_bytes!("../../../../Assets/Brand/bonsai-mark-dark.svg");
        Arc::new(Image::from_bytes(ImageFormat::Svg, svg.to_vec()))
    });
    match mode {
        ThemeMode::Dark => DARK.clone(),
        ThemeMode::Light => LIGHT.clone(),
    }
}

/// A sentence that starts with a shortcut, written the way `os` writes it:
/// "⌘K does everything" on macOS and "Ctrl+K does everything" elsewhere.
fn shortcut_sentence(source: &str, rest: &str, os: OperatingSystem) -> SharedString {
    format!("{} {rest}", format_shortcut(source, os)).into()
}

/// Four things worth knowing on day one, on the Welcome screen, so the
/// features that make Bonsai different are seen before they're needed.
fn welcome_highlights(c: &UiColors, os: OperatingSystem) -> impl IntoElement + use<> {
    let card = |icon: LucideIcon, title: SharedString, body: &'static str| {
        div()
            .w(px(290.))
            .min_h(px(84.))
            .flex()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(c.muted)
            .child(lucide(icon).size(px(16.)).flex_none().text_color(c.primary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(c.muted_foreground)
                            .child(body),
                    ),
            )
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(c.muted_foreground)
                .child("Good to know"),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(12.))
                .child(card(
                    LucideIcon::Command,
                    shortcut_sentence("secondary-k", "does everything", os),
                    "Type what you want to do. It also suggests what's next for the repository.",
                ))
                .child(card(
                    LucideIcon::Undo2,
                    shortcut_sentence("secondary-z", "undoes Git", os),
                    "Undo a commit, a branch switch, a discard or a deleted branch.",
                ))
                .child(card(
                    LucideIcon::ShieldExclamationPoint,
                    "Purge a leaked secret".into(),
                    "Find .env files and credentials in history and remove them from every commit.",
                ))
                .child(card(
                    LucideIcon::GitPullRequest,
                    "Pull requests, issues and CI".into(),
                    "Review, merge and rerun without leaving the app, on GitHub, GitLab, Bitbucket, Gitea or Azure DevOps.",
                )),
        )
}

/// How long the Welcome screen keeps recent repositories' summaries before
/// reading them again.
const RECENT_SUMMARY_AGE: Duration = Duration::from_secs(30);

/// Reads the summaries of `paths` side by side, leaving out any Git can't
/// read.
fn recent_summaries(git: &Git, paths: Vec<PathBuf>) -> HashMap<PathBuf, Summary> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .into_iter()
            .map(|path| {
                scope.spawn(move || {
                    let summary = Repository::open(git, &path)
                        .and_then(|repository| repository.summary())
                        .ok()?;
                    Some((path, summary))
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok().flatten())
            .collect()
    })
}

/// The words a recent repository's row shows for its changes and sync
/// state, such as `3 changes` and `↑1 ↓2`.
#[must_use]
fn recent_summary_text(summary: &Summary) -> (Option<String>, Option<String>) {
    let changes = match summary.changes {
        0 => None,
        1 => Some("1 change".to_owned()),
        n => Some(format!("{n} changes")),
    };
    let sync = summary.ahead_behind.and_then(|(ahead, behind)| {
        let mut parts = Vec::new();
        if ahead > 0 {
            parts.push(format!("↑{ahead}"));
        }
        if behind > 0 {
            parts.push(format!("↓{behind}"));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    });
    (changes, sync)
}

/// A recent repository's branch, changes and sync state, at the end of its
/// Welcome row.
fn recent_summary(summary: &Summary, c: &UiColors) -> impl IntoElement {
    let (changes, sync) = recent_summary_text(summary);
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .text_xs()
        .text_color(c.muted_foreground)
        .when_some(changes, |this, changes| {
            this.child(div().text_color(c.warning).child(changes))
        })
        .when_some(sync, |this, sync| this.child(div().child(sync)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .max_w(px(160.))
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(c.muted)
                .child(
                    lucide(LucideIcon::GitBranch)
                        .size(px(11.))
                        .flex_none()
                        .text_color(c.muted_foreground),
                )
                .child(
                    div().truncate().child(
                        summary
                            .branch
                            .clone()
                            .unwrap_or_else(|| "Detached".to_owned()),
                    ),
                ),
        )
}

/// The date and time (UTC) for a bundle's suggested name, so bundles
/// saved one after another sort in the order they must be fetched and a
/// second one the same day doesn't offer to replace the first.
fn bundle_stamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let days = i32::try_from(seconds / 86_400).unwrap_or_default();
    let (year, month, day) = bonsai_git::civil_from_days(days);
    let minutes = seconds % 86_400 / 60;
    format!(
        "{year:04}-{month:02}-{day:02}-{:02}{:02}",
        minutes / 60,
        minutes % 60
    )
}

/// A line an operation leaves for its done notice.
/// The operation that fetches every remote of a tab's repository, as
/// the sync bar names it.
const FETCH_ALL_REMOTES: &str = "Fetch all remotes";

impl Drop for Workspace {
    fn drop(&mut self) {
        // Fetches nobody will hear the end of.
        if let Some(cancel) = self.fetch_all.take() {
            cancel.cancel();
        }
    }
}

type NoteSlot = std::sync::Arc<std::sync::Mutex<Option<String>>>;
