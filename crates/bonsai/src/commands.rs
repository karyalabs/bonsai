//! Every user command in one table: its action, key binding, menu bar
//! placement and command palette entry come from here (ADR 5).

use std::path::{Path, PathBuf};

use gpui_kit::{Action, App, KeyBinding, Menu, MenuItem, SharedString, actions};

/// Opens a recently opened repository, from File > Open Recent or the Dock.
#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(namespace = bonsai, no_json)]
pub struct OpenRecent(pub PathBuf);

actions!(
    bonsai,
    [
        Quit,
        OpenRepository,
        NewRepository,
        CloneRepository,
        ShowWelcome,
        ManageAccounts,
        ShowSettings,
        OpenInTerminal,
        OpenOnWeb,
        CloseTab,
        NextTab,
        PreviousTab,
        ShowCommandPalette,
        ToggleSidebar,
        ShowChanges,
        ShowHistory,
        ShowFiles,
        GoToFile,
        ShowCompare,
        ShowReflog,
        ShowInsights,
        ShowTools,
        ShowActivity,
        ShowPullRequests,
        ShowIssues,
        ShowRuns,
        ShowReleases,
        ShowInbox,
        Refresh,
        Undo,
        Redo,
        Commit,
        Fetch,
        Pull,
        Push,
        PurgeFromHistory,
        FixAuthors,
        MoveIntoLfs,
        ScanHistory,
        StartBisect,
        AddSubmodule,
        Subtrees,
        RepositorySettings,
        GitSettings,
        CheckConnection,
        CleanUpBranches,
        RemoveIgnoredFiles,
        RestoreDeletedFiles,
        RecoverLostFiles,
        LocalHistory,
        LearnResolutions,
        ReadableDiffs,
        ConflictForecast,
        ExportRules,
        PrepareOffline,
        TestCommits,
        FindDuplicates,
        CompareBranchVersions,
        ReviewSinceLastLook,
        OptimizeRepository,
        CheckRepository,
        GitFlow,
        ApplyPatch,
        SaveBundle,
        SaveBundleSince,
        AnonymizedCopy,
        RequestPull,
        ReviewResolution,
        FetchAll,
        OnlyHere,
        FetchBundle,
        SplitFolder,
        ShowLastPull,
        SyncTags,
        PublishRepository,
        CreatePullRequest,
        NewIssue,
        ForkRepository,
        StashChanges,
        SwitchBranch,
        SwitchToPreviousBranch,
        CommitAndPush,
        AbsorbStaged,
        NewBranch,
        ShowAbout,
        CheckForUpdates,
        HideApp,
        HideOtherApps,
        ShowAllApps,
        Minimize,
        Zoom,
        ToggleFullScreen,
        ShowKeyboardShortcuts,
        ShowReleaseNotes,
        ReportIssue,
        RevealInFinder,
        OpenInEditor,
        CopyRepositoryPath,
        ClearRecents,
        Find,
        StageAll,
        UnstageAll,
        DiscardAll,
        AmendLastCommit,
        MergeBranch,
        RebaseBranch,
        NewTag,
        AddRemote,
        ApplyLatestStash,
        ContinueOperation,
        SkipOperation,
        AbortOperation,
    ]
);

/// How many recent repositories File > Open Recent lists.
pub const MENU_RECENTS: usize = 10;
/// How many the Dock menu lists.
pub const DOCK_RECENTS: usize = 6;

/// Where a command sits in the menu bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPlacement {
    App,
    File,
    Edit,
    View,
    Repository,
    Window,
    Help,
}

impl MenuPlacement {
    const ORDER: [Self; 7] = [
        Self::App,
        Self::File,
        Self::Edit,
        Self::View,
        Self::Repository,
        Self::Window,
        Self::Help,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::App => "Bonsai",
            Self::File => "File",
            Self::Edit => "Edit",
            Self::View => "View",
            Self::Repository => "Repository",
            Self::Window => "Window",
            Self::Help => "Help",
        }
    }
}

/// One user command.
pub struct CommandSpec {
    /// Stable ID, used as the palette value.
    pub id: &'static str,
    pub label: &'static str,
    /// Palette group heading.
    pub group: &'static str,
    /// A GPUI keystroke source; `secondary-` is Cmd on macOS, Ctrl elsewhere.
    pub keys: &'static [&'static str],
    pub menu: Option<MenuPlacement>,
    /// Start a new menu section before this command.
    pub separator_before: bool,
    pub palette: bool,
    /// Extra palette search terms.
    pub keywords: &'static [&'static str],
    pub action: fn() -> Box<dyn Action>,
}

macro_rules! command {
    ($action:ident, $id:literal, $label:literal, $group:literal, keys: [$($key:literal),*], menu: $menu:expr, palette: $palette:literal $(, separator: $sep:literal)? $(, keywords: [$($kw:literal),*])?) => {
        CommandSpec {
            id: $id,
            label: $label,
            group: $group,
            keys: &[$($key),*],
            menu: $menu,
            separator_before: false $(|| $sep)?,
            palette: $palette,
            keywords: &[$($($kw),*)?],
            action: || Box::new($action),
        }
    };
}

/// All commands, in menu order.
pub const COMMANDS: &[CommandSpec] = &[
    command!(ShowAbout, "app.about", "About Bonsai", "Bonsai", keys: [], menu: Some(MenuPlacement::App), palette: true, keywords: ["version", "info", "credits"]),
    command!(CheckForUpdates, "app.check-updates", "Check for Updates…", "Bonsai", keys: [], menu: Some(MenuPlacement::App), palette: true, keywords: ["update", "upgrade", "new version", "release", "install"]),
    command!(ShowSettings, "app.settings", "Settings…", "Bonsai", keys: ["secondary-,"], menu: Some(MenuPlacement::App), palette: true, separator: true, keywords: ["preferences", "options", "appearance", "theme", "editor", "git path"]),
    command!(ManageAccounts, "app.accounts", "Accounts…", "Bonsai", keys: [], menu: Some(MenuPlacement::App), palette: true, keywords: ["sign in", "github", "gitlab", "bitbucket", "token", "login"]),
    command!(HideApp, "app.hide", "Hide Bonsai", "Bonsai", keys: ["secondary-h"], menu: Some(MenuPlacement::App), palette: false, separator: true),
    command!(HideOtherApps, "app.hide-others", "Hide Others", "Bonsai", keys: ["secondary-alt-h"], menu: Some(MenuPlacement::App), palette: false),
    command!(ShowAllApps, "app.show-all", "Show All", "Bonsai", keys: [], menu: Some(MenuPlacement::App), palette: false),
    command!(Quit, "app.quit", "Quit Bonsai", "Bonsai", keys: ["secondary-q"], menu: Some(MenuPlacement::App), palette: false, separator: true),
    command!(OpenRepository, "file.open", "Open Repository…", "Repository", keys: ["secondary-o"], menu: Some(MenuPlacement::File), palette: true, keywords: ["add", "folder"]),
    command!(NewRepository, "file.new", "New Repository…", "Repository", keys: ["secondary-n"], menu: Some(MenuPlacement::File), palette: true, keywords: ["init", "create"]),
    command!(CloneRepository, "file.clone", "Clone Repository…", "Repository", keys: ["secondary-shift-o"], menu: Some(MenuPlacement::File), palette: true, keywords: ["download", "url", "remote"]),
    command!(ShowWelcome, "file.new-tab", "New Tab", "Window", keys: ["secondary-t"], menu: Some(MenuPlacement::File), palette: true, keywords: ["welcome", "recent"]),
    command!(CloseTab, "file.close-tab", "Close Tab", "Window", keys: ["secondary-w"], menu: Some(MenuPlacement::File), palette: true, separator: true),
    command!(Undo, "edit.undo", "Undo", "Edit", keys: ["secondary-z"], menu: Some(MenuPlacement::Edit), palette: true, keywords: ["revert", "back", "uncommit", "restore", "take back"]),
    command!(Redo, "edit.redo", "Redo", "Edit", keys: ["secondary-shift-z"], menu: Some(MenuPlacement::Edit), palette: true, keywords: ["again", "repeat"]),
    command!(Find, "edit.find", "Find", "Edit", keys: ["secondary-f"], menu: Some(MenuPlacement::Edit), palette: true, separator: true, keywords: ["search", "filter", "grep", "look for"]),
    command!(ShowCommandPalette, "view.command-palette", "Command Palette…", "View", keys: ["secondary-shift-p", "secondary-k"], menu: Some(MenuPlacement::View), palette: false),
    command!(ToggleSidebar, "view.toggle-sidebar", "Toggle Sidebar", "Window", keys: ["secondary-ctrl-s"], menu: Some(MenuPlacement::View), palette: true, separator: true),
    command!(ShowChanges, "view.changes", "Show Changes", "View", keys: ["secondary-1"], menu: Some(MenuPlacement::View), palette: true, separator: true, keywords: ["status", "working tree", "stage"]),
    command!(ShowHistory, "view.history", "Show History", "View", keys: ["secondary-2"], menu: Some(MenuPlacement::View), palette: true, keywords: ["log", "commits", "graph"]),
    command!(ShowFiles, "view.files", "Show Files", "View", keys: ["secondary-6"], menu: Some(MenuPlacement::View), palette: true, keywords: ["explorer", "browse", "tree", "tracked"]),
    command!(GoToFile, "view.go-to-file", "Go to File…", "View", keys: ["secondary-p"], menu: Some(MenuPlacement::View), palette: true, keywords: ["open", "find", "quick open", "jump", "path"]),
    command!(ShowCompare, "view.compare", "Compare Branches", "View", keys: ["secondary-8"], menu: Some(MenuPlacement::View), palette: true, keywords: ["diff", "ahead", "behind", "branches", "range"]),
    command!(ShowReflog, "view.reflog", "Recover Lost Commits", "View", keys: ["secondary-7"], menu: Some(MenuPlacement::View), palette: true, keywords: ["reflog", "recover", "lost commits", "undo", "restore", "reset"]),
    command!(ShowInsights, "view.insights", "Show Insights", "View", keys: ["secondary-9"], menu: Some(MenuPlacement::View), palette: true, keywords: ["stats", "statistics", "contributors", "authors", "activity", "heatmap", "churn"]),
    command!(ShowTools, "view.tools", "Show All Tools", "View", keys: ["secondary-shift-k"], menu: Some(MenuPlacement::View), palette: true, keywords: ["features", "everything", "more", "utilities", "advanced", "what can"]),
    command!(ShowActivity, "view.activity", "Show Command Log", "View", keys: ["secondary-3"], menu: Some(MenuPlacement::View), palette: true, keywords: ["log", "commands", "output", "errors"]),
    command!(ShowPullRequests, "view.pull-requests", "Show Pull Requests", "View", keys: ["secondary-4"], menu: Some(MenuPlacement::View), palette: true, keywords: ["pr", "merge requests", "review", "github", "gitlab", "bitbucket", "azure devops"]),
    command!(ShowIssues, "view.issues", "Show Issues", "View", keys: ["secondary-5"], menu: Some(MenuPlacement::View), palette: true, keywords: ["bugs", "tickets", "work items", "boards", "azure devops", "github", "gitlab"]),
    command!(ShowRuns, "view.runs", "Show CI Runs", "View", keys: ["secondary-0"], menu: Some(MenuPlacement::View), palette: true, keywords: ["actions", "workflows", "pipelines", "builds", "checks", "rerun", "cancel", "azure devops"]),
    command!(ShowInbox, "view.inbox", "Show Inbox", "View", keys: [], menu: Some(MenuPlacement::View), palette: true, keywords: ["notifications", "todos", "to-dos", "mentions", "unread", "github", "gitlab"]),
    command!(ShowReleases, "view.releases", "Show Releases", "View", keys: [], menu: Some(MenuPlacement::View), palette: true, keywords: ["tags", "versions", "downloads", "assets", "github", "gitlab"]),
    command!(Commit, "repository.commit", "Commit", "Repository", keys: ["secondary-enter"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["save", "amend"]),
    command!(CommitAndPush, "repository.commit-push", "Commit and Push", "Repository", keys: ["secondary-shift-enter"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["save", "upload"]),
    command!(StageAll, "repository.stage-all", "Stage All", "Repository", keys: ["secondary-shift-a"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["add", "add all", "index", "include"]),
    command!(UnstageAll, "repository.unstage-all", "Unstage All", "Repository", keys: ["secondary-shift-u"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["reset", "remove from commit", "index"]),
    command!(DiscardAll, "repository.discard-all", "Discard All Changes…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["revert", "throw away", "restore", "checkout", "clean", "reset"]),
    command!(AmendLastCommit, "repository.amend", "Amend Last Commit", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["edit last commit", "reword", "fix", "message", "change commit"]),
    command!(AbsorbStaged, "repository.absorb", "Absorb Staged Changes…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["fixup", "amend", "autosquash", "fold", "earlier commits"]),
    command!(Fetch, "repository.fetch", "Fetch", "Repository", keys: ["secondary-alt-f"], menu: Some(MenuPlacement::Repository), palette: true, separator: true, keywords: ["download", "update", "remote"]),
    command!(Pull, "repository.pull", "Pull", "Repository", keys: ["secondary-alt-l"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["download", "merge", "rebase", "update"]),
    command!(Push, "repository.push", "Push", "Repository", keys: ["secondary-alt-p"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["upload", "publish", "remote"]),
    command!(SwitchBranch, "repository.switch-branch", "Switch Branch…", "Repository", keys: ["secondary-b"], menu: Some(MenuPlacement::Repository), palette: true, separator: true, keywords: ["checkout", "branch", "change"]),
    command!(SwitchToPreviousBranch, "repository.switch-previous-branch", "Switch to Previous Branch", "Repository", keys: ["secondary-alt-b"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["checkout", "back", "last", "recent", "toggle", "-"]),
    command!(NewBranch, "repository.new-branch", "New Branch…", "Repository", keys: ["secondary-shift-b"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["create", "branch"]),
    command!(MergeBranch, "repository.merge", "Merge into Current Branch…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["merge branch", "integrate", "combine", "bring in"]),
    command!(RebaseBranch, "repository.rebase", "Rebase Current Branch onto…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["rebase", "replay", "move branch", "update branch", "linear"]),
    command!(NewTag, "repository.new-tag", "New Tag…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["create tag", "version", "release", "label"]),
    command!(AddRemote, "repository.add-remote", "Add Remote…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["origin", "upstream", "url", "fork", "remote add"]),
    command!(StashChanges, "repository.stash", "Stash Changes…", "Repository", keys: ["secondary-alt-s"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["save", "shelve", "set aside"]),
    command!(ApplyLatestStash, "repository.apply-latest-stash", "Apply and Drop Latest Stash", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["stash pop", "pop", "unstash", "unshelve", "bring back", "restore"]),
    command!(PublishRepository, "repository.publish", "Publish Repository…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["github", "gitlab", "bitbucket", "create", "upload", "remote", "origin"]),
    command!(CreatePullRequest, "repository.create-pull-request", "New Pull Request…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["pr", "merge request", "review", "open", "github", "gitlab", "bitbucket"]),
    command!(ForkRepository, "repository.fork", "Fork Repository", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["fork", "copy", "contribute", "github", "gitlab", "gitea"]),
    command!(NewIssue, "repository.new-issue", "New Issue…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["bug", "ticket", "report", "github", "gitlab"]),
    command!(AnonymizedCopy, "repository.anonymized-copy", "Save Anonymized Copy…", "Repository", keys: [], menu: None, palette: true, keywords: ["anonymize", "anonymous", "bug report", "privacy", "redact", "share", "reproduce", "fast-export"]),
    command!(ContinueOperation, "repository.continue", "Continue Merge or Rebase", "Repository", keys: [], menu: None, palette: true, keywords: ["continue", "resume", "rebase", "merge", "cherry-pick", "revert", "go on"]),
    command!(SkipOperation, "repository.skip", "Skip This Commit and Continue", "Repository", keys: [], menu: None, palette: true, keywords: ["skip", "rebase", "cherry-pick", "revert", "leave out"]),
    command!(AbortOperation, "repository.abort", "Abort Merge or Rebase", "Repository", keys: [], menu: None, palette: true, keywords: ["abort", "cancel", "stop", "rebase", "merge", "cherry-pick", "revert", "give up"]),
    command!(ReviewResolution, "repository.review-resolution", "Review Resolution", "Repository", keys: [], menu: None, palette: true, keywords: ["auto_merge", "auto merge", "conflict", "resolution", "resolved", "what did i change", "merge", "rebase", "cherry-pick"]),
    command!(RequestPull, "repository.request-pull", "Copy Pull Request Summary", "Repository", keys: [], menu: None, palette: true, keywords: ["request-pull", "request pull", "email", "maintainer", "mailing list", "kernel", "pull request", "summary", "shortlog"]),
    command!(FetchAll, "app.fetch-all", "Fetch All Repositories", "Repository", keys: [], menu: None, palette: true, keywords: ["fetch", "update", "refresh", "every", "all", "recent", "pinned", "repositories", "sync"]),
    command!(OnlyHere, "app.only-here", "What's Only on This Mac…", "Repository", keys: [], menu: None, palette: true, keywords: ["unpushed", "not pushed", "backup", "local only", "only here", "stashes", "uncommitted", "every", "all", "repositories", "before wiping", "new computer", "safe"]),
    command!(SaveBundle, "repository.save-bundle", "Save as Bundle…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["bundle", "backup", "offline", "export", "archive", "usb", "transfer", "move"]),
    command!(SaveBundleSince, "repository.save-bundle-since", "Save New Commits as Bundle…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["bundle", "incremental", "offline", "sneakernet", "usb", "transfer", "since", "changes"]),
    command!(FetchBundle, "repository.fetch-bundle", "Fetch from Bundle…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["bundle", "import", "offline", "usb", "transfer", "pull", "apply"]),
    command!(SplitFolder, "repository.split-folder", "Split Folder into New Repository…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["split", "subtree", "extract", "folder", "directory", "monorepo", "new repository", "history"]),
    command!(ShowLastPull, "repository.last-pull", "Show What the Last Pull Brought In", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["pull", "new", "incoming", "since", "changed", "what's new", "catch up", "updates"]),
    command!(SyncTags, "repository.sync-tags", "Sync Tags…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["tags", "push tags", "fetch tags", "release", "version", "remote", "missing tags"]),
    command!(ApplyPatch, "repository.apply-patch", "Apply Patch…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["patch", "diff", "am", "mailbox", "email", "import"]),
    command!(PurgeFromHistory, "repository.purge", "Purge from History…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: true, keywords: ["remove", "secret", "env", "rewrite", "filter", "delete file"]),
    command!(MoveIntoLfs, "repository.move-into-lfs", "Move Files into Git LFS…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["lfs", "large files", "migrate", "big files", "psd", "binary", "shrink", "rewrite", "git lfs migrate"]),
    command!(FixAuthors, "repository.fix-authors", "Fix Authors in History…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["author", "email", "name", "committer", "identity", "rewrite", "mailmap", "wrong email", "change author"]),
    command!(ScanHistory, "repository.scan-history", "Find Secrets and Large Files…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["secret", "credential", "token", "key", "leak", "large", "big", "size", "purge"]),
    command!(StartBisect, "repository.bisect", "Find a Bad Commit (Bisect)…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["bisect", "regression", "bug", "broke", "search"]),
    command!(AddSubmodule, "repository.add-submodule", "Add Submodule…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["submodule", "vendor", "dependency", "nested"]),
    command!(Subtrees, "repository.subtrees", "Subtrees…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["subtree", "vendor", "dependency", "embed", "monorepo", "git subtree", "pull subtree", "push subtree"]),
    command!(CleanUpBranches, "repository.clean-up-branches", "Clean Up Branches…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["delete", "merged", "stale", "gone", "prune", "old", "tidy"]),
    command!(RemoveIgnoredFiles, "repository.remove-ignored", "Remove Ignored Files…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["clean", "gitignore", "ignored", "build", "cache", "node_modules", "target", "disk", "space", "size", "still tracked", "tracked but ignored", "stop tracking", "rm --cached", "untrack"]),
    command!(RestoreDeletedFiles, "repository.restore-deleted", "Restore Deleted Files…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["deleted", "removed", "lost", "recover", "undelete", "bring back", "missing", "history"]),
    command!(LocalHistory, "repository.local-history", "Local History…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["local history", "snapshot", "lost", "recover", "uncommitted", "overwritten", "reset hard", "undo", "backup", "timeline"]),
    command!(LearnResolutions, "repository.learn-resolutions", "Learn Resolutions from Past Merges…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["rerere", "conflict", "resolution", "remember", "train", "rerere-train", "merge", "learn", "replay", "resolve automatically"]),
    command!(ReadableDiffs, "repository.readable-diffs", "Readable Diffs…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["textconv", "plist", "binary", "strings", "localizable", "docx", "rtf", "sqlite", "database", "plutil", "textutil", "diff as text", "convert"]),
    command!(ConflictForecast, "repository.conflict-forecast", "Conflict Forecast…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["merge", "conflict", "predict", "branches", "merge-tree", "trial merge", "will it conflict", "overlap", "collide"]),
    command!(ExportRules, "repository.export-rules", "Export Rules…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["export-ignore", "export-subst", "archive", "zip", "tarball", "release", "gitattributes", "leave out", "source download"]),
    command!(PrepareOffline, "repository.prepare-offline", "Get Ready to Work Offline…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["offline", "plane", "flight", "travel", "download", "backfill", "unshallow", "partial", "lfs", "submodules", "no internet", "airplane"]),
    command!(FindDuplicates, "repository.find-duplicates", "Find Duplicate Commits…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["duplicate", "twice", "copies", "patch-id", "cherry", "pull after rebase", "clean up", "double"]),
    command!(TestCommits, "repository.test-commits", "Test Every Commit…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["test", "build", "ci", "each commit", "exec", "rebase --exec", "check", "bisect", "lint", "compile"]),
    command!(RecoverLostFiles, "repository.lost-files", "Recover Lost Files…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["lost", "recover", "reset hard", "discarded", "staged", "dangling", "unreachable", "blob", "fsck", "gone", "overwritten"]),
    command!(ReviewSinceLastLook, "repository.since-last-look", "Review Since Last Look…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["range-diff", "upstream", "force push", "colleague", "fetch", "review", "what changed", "since", "new commits"]),
    command!(CompareBranchVersions, "repository.branch-versions", "Compare Branch Versions…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["range-diff", "rebase", "amend", "force push", "before", "previous", "interdiff", "rewrite", "what changed"]),
    command!(GitFlow, "repository.git-flow", "Git Flow…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["flow", "gitflow", "feature", "release", "hotfix", "develop", "start", "finish"]),
    command!(OptimizeRepository, "repository.optimize", "Optimize Repository…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["gc", "garbage", "pack", "compress", "size", "smaller", "maintenance", "clean", "disk", "partial", "blobless", "offline", "download", "missing"]),
    command!(CheckRepository, "repository.check", "Check for Damage…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["fsck", "corrupt", "broken", "missing", "integrity", "verify", "health", "repair"]),
    command!(RepositorySettings, "repository.settings", "Repository Settings…", "Repository", keys: ["secondary-alt-,"], menu: Some(MenuPlacement::Repository), palette: true, separator: true, keywords: ["config", "identity", "name", "email", "signing", "gpg", "ssh", "hooks", "prune"]),
    command!(GitSettings, "repository.git-settings", "Git Settings…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["config", "gitconfig", "git config", "alias", "include", "insteadof", "where is this set", "global", "system", "setting"]),
    command!(CheckConnection, "repository.check-connection", "Check Connection…", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, separator: false, keywords: ["network", "proxy", "certificate", "ssl", "tls", "vpn", "firewall", "can't fetch", "cannot push", "timeout", "unreachable", "diagnose", "remote", "ssh"]),
    command!(OpenInTerminal, "repository.terminal", "Open in Terminal", "Repository", keys: ["secondary-alt-t"], menu: Some(MenuPlacement::Repository), palette: true, separator: true, keywords: ["shell", "console", "command line"]),
    command!(RevealInFinder, "repository.reveal", "Show in Finder", "Repository", keys: ["secondary-shift-r"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["reveal", "folder", "finder", "files", "directory"]),
    command!(OpenInEditor, "repository.editor", "Open in Editor", "Repository", keys: ["secondary-shift-e"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["code", "zed", "vs code", "vscode", "cursor", "project", "edit"]),
    command!(ClearRecents, "file.clear-recents", "Clear Recent Repositories", "Repository", keys: [], menu: None, palette: true, keywords: ["recent", "history", "forget"]),
    command!(CopyRepositoryPath, "repository.copy-path", "Copy Repository Path", "Repository", keys: [], menu: None, palette: true, keywords: ["path", "folder", "clipboard", "location"]),
    command!(OpenOnWeb, "repository.open-web", "Open in Browser", "Repository", keys: [], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["github", "gitlab", "bitbucket", "website", "web", "online", "remote"]),
    command!(Refresh, "repository.refresh", "Refresh", "Repository", keys: ["secondary-r"], menu: Some(MenuPlacement::Repository), palette: true, keywords: ["reload", "status"]),
    command!(Minimize, "window.minimize", "Minimize", "Window", keys: ["secondary-m"], menu: Some(MenuPlacement::Window), palette: false),
    command!(Zoom, "window.zoom", "Zoom", "Window", keys: [], menu: Some(MenuPlacement::Window), palette: true, keywords: ["maximize", "fill", "window size"]),
    command!(ToggleFullScreen, "window.full-screen", "Toggle Full Screen", "Window", keys: ["secondary-ctrl-f"], menu: Some(MenuPlacement::Window), palette: true, keywords: ["fullscreen", "maximize"]),
    command!(NextTab, "window.next-tab", "Show Next Tab", "Window", keys: ["ctrl-tab", "secondary-shift-]"], menu: Some(MenuPlacement::Window), palette: true, separator: true),
    command!(PreviousTab, "window.previous-tab", "Show Previous Tab", "Window", keys: ["ctrl-shift-tab", "secondary-shift-["], menu: Some(MenuPlacement::Window), palette: true),
    command!(ShowKeyboardShortcuts, "help.shortcuts", "Keyboard Shortcuts", "Help", keys: ["secondary-/"], menu: Some(MenuPlacement::Help), palette: true, keywords: ["keys", "hotkeys", "bindings", "cheat sheet"]),
    command!(ShowReleaseNotes, "help.release-notes", "What's New in Bonsai", "Help", keys: [], menu: Some(MenuPlacement::Help), palette: true, keywords: ["release notes", "changelog", "changes", "new"]),
    command!(ReportIssue, "help.report-issue", "Report an Issue…", "Help", keys: [], menu: Some(MenuPlacement::Help), palette: true, separator: true, keywords: ["bug", "feedback", "problem", "github"]),
];

/// Looks up a command by its palette value.
#[must_use]
pub fn find(id: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|command| command.id == id)
}

/// Binds every command's keys and installs the menu bar.
pub fn install(cx: &mut App) {
    let bindings: Vec<KeyBinding> = COMMANDS
        .iter()
        .flat_map(|command| {
            command.keys.iter().map(|keys| {
                KeyBinding::load(keys, (command.action)(), None, false, None, cx).unwrap_or_else(
                    |error| panic!("{} has a bad key binding: {error:?}", command.id),
                )
            })
        })
        .collect();
    cx.bind_keys(bindings);
    cx.set_menus(menus(&[]));
}

/// Rebuilds the menu bar's File > Open Recent and the Dock menu from
/// `recents`, most recent first.
pub fn set_recents(recents: &[PathBuf], cx: &mut App) {
    cx.set_menus(menus(recents));
    cx.set_dock_menu(
        recents
            .iter()
            .take(DOCK_RECENTS)
            .map(|path| recent_item(path))
            .collect(),
    );
}

fn recent_item(path: &Path) -> MenuItem {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    MenuItem::Action {
        name: name.into(),
        action: Box::new(OpenRecent(path.to_path_buf())),
        os_action: None,
        checked: false,
        disabled: false,
    }
}

/// File > Open Recent: the repositories, then Clear Menu.
fn open_recent_menu(recents: &[PathBuf]) -> MenuItem {
    let mut items: Vec<MenuItem> = recents
        .iter()
        .take(MENU_RECENTS)
        .map(|path| recent_item(path))
        .collect();
    if !items.is_empty() {
        items.push(MenuItem::separator());
    }
    items.push(MenuItem::Action {
        name: "Clear Menu".into(),
        action: Box::new(ClearRecents),
        os_action: None,
        checked: false,
        disabled: recents.is_empty(),
    });
    MenuItem::Submenu(Menu::new("Open Recent").items(items))
}

/// Cut, Copy, Paste and Select All, after Undo and Redo. The focused text
/// handles them and binds their keys, so they aren't commands.
fn add_text_items(items: &mut Vec<MenuItem>) {
    use gpui_kit::{OsAction, base::input};
    let item = |name: &'static str, action: Box<dyn Action>, os_action| MenuItem::Action {
        name: name.into(),
        action,
        os_action: Some(os_action),
        checked: false,
        disabled: false,
    };
    let after = items
        .iter()
        .rposition(|i| matches!(i, MenuItem::Action { name, .. } if name.as_ref() == "Redo"))
        .map_or(0, |at| at + 1);
    items.splice(
        after..after,
        [
            MenuItem::separator(),
            item("Cut", Box::new(input::Cut), OsAction::Cut),
            item("Copy", Box::new(input::Copy), OsAction::Copy),
            item("Paste", Box::new(input::Paste), OsAction::Paste),
            item(
                "Select All",
                Box::new(input::SelectAll),
                OsAction::SelectAll,
            ),
        ],
    );
}

fn menus(recents: &[PathBuf]) -> Vec<Menu> {
    MenuPlacement::ORDER
        .into_iter()
        .map(|placement| {
            let mut items = Vec::new();
            for command in COMMANDS.iter().filter(|c| c.menu == Some(placement)) {
                if command.separator_before && !items.is_empty() {
                    items.push(MenuItem::separator());
                }
                items.push(MenuItem::Action {
                    name: SharedString::new_static(command.label),
                    action: (command.action)(),
                    os_action: None,
                    checked: false,
                    disabled: false,
                });
                if command.id == "file.open" {
                    items.push(open_recent_menu(recents));
                }
            }
            if placement == MenuPlacement::Edit {
                add_text_items(&mut items);
            }
            Menu::new(placement.title()).items(items)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn ids_and_keys_are_unique() {
        let mut ids = HashSet::new();
        let mut keys = HashSet::new();
        for command in COMMANDS {
            assert!(ids.insert(command.id), "duplicate id {}", command.id);
            for key in command.keys {
                assert!(keys.insert(*key), "duplicate key {key}");
            }
        }
    }

    #[test]
    fn every_command_is_reachable_from_the_menu_or_the_palette() {
        for command in COMMANDS {
            assert!(
                command.menu.is_some() || command.palette,
                "{} is in neither the menu bar nor the palette",
                command.id
            );
        }
    }

    #[test]
    fn every_menu_command_appears_in_the_menu_bar() {
        let menus = menus(&[]);
        let names: Vec<String> = menus
            .iter()
            .flat_map(|menu| &menu.items)
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        for command in COMMANDS.iter().filter(|c| c.menu.is_some()) {
            assert!(
                names.iter().any(|n| n == command.label),
                "{} missing",
                command.id
            );
        }
    }

    #[test]
    fn the_edit_menu_has_the_text_items() {
        let menus = menus(&[]);
        let edit = menus.iter().find(|m| m.name.as_ref() == "Edit").unwrap();
        let names: Vec<&str> = edit
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            ["Undo", "Redo", "Cut", "Copy", "Paste", "Select All", "Find"]
        );
    }

    #[test]
    fn open_recent_lists_recents_under_open_with_clear_menu() {
        let recents: Vec<PathBuf> = (0..12)
            .map(|i| PathBuf::from(format!("/src/r{i}")))
            .collect();
        let menus = menus(&recents);
        let file = menus.iter().find(|m| m.name.as_ref() == "File").unwrap();
        let position = |label: &str| {
            file.items.iter().position(|item| match item {
                MenuItem::Action { name, .. } => name.as_ref() == label,
                MenuItem::Submenu(menu) => menu.name.as_ref() == label,
                _ => false,
            })
        };
        assert_eq!(
            position("Open Recent"),
            position("Open Repository…").map(|i| i + 1)
        );
        let Some(MenuItem::Submenu(recent)) = file.items.iter().find(
            |item| matches!(item, MenuItem::Submenu(menu) if menu.name.as_ref() == "Open Recent"),
        ) else {
            panic!("no Open Recent");
        };
        let names: Vec<String> = recent
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(names.len(), MENU_RECENTS + 1);
        assert_eq!(names[0], "r0");
        assert_eq!(names.last().unwrap(), "Clear Menu");
    }

    #[gpui_kit::test]
    fn every_binding_parses(cx: &mut gpui_kit::TestAppContext) {
        cx.update(install);
    }
}
