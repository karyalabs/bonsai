//! Tools: one page that lists everything Bonsai can do beyond the daily
//! loop of changes, history and sync, each with what it's for, so a feature
//! never depends on someone stumbling over its menu item.

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, InteractiveElement as _, IntoElement, OperatingSystem, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::{
    commands,
    ui::{
        kbd::{Kbd, format_shortcut},
        theme::UiTheme,
    },
};

/// One tool: the command it runs and how the page describes it.
pub struct Tool {
    pub command: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub icon: LucideIcon,
    /// Only for a repository with a GitHub, GitLab, Bitbucket, Gitea or Azure DevOps remote.
    pub hosted: bool,
}

const fn tool(
    command: &'static str,
    title: &'static str,
    description: &'static str,
    icon: LucideIcon,
) -> Tool {
    Tool {
        command,
        title,
        description,
        icon,
        hosted: false,
    }
}

const fn hosted(
    command: &'static str,
    title: &'static str,
    description: &'static str,
    icon: LucideIcon,
) -> Tool {
    Tool {
        command,
        title,
        description,
        icon,
        hosted: true,
    }
}

/// The page's groups, in order: each a heading, a line on what the group is
/// for, and its tools.
pub const GROUPS: &[(&str, &str, &[Tool])] = &[
    (
        "Understand",
        "See what happened and how branches differ.",
        &[
            tool(
                "view.compare",
                "Compare Branches",
                "What one branch has that another doesn't, commit by commit and file by file.",
                LucideIcon::GitCompareArrows,
            ),
            tool(
                "view.insights",
                "Insights",
                "Who works on what, when commits happen, and which files change most.",
                LucideIcon::ChartColumn,
            ),
            tool(
                "repository.conflict-forecast",
                "Conflict Forecast",
                "Which branches will conflict when they merge, with the main branch or each other.",
                LucideIcon::GitMerge,
            ),
            tool(
                "repository.branch-versions",
                "Compare Branch Versions",
                "What changed in a branch after a rebase or force push.",
                LucideIcon::Layers,
            ),
            tool(
                "view.activity",
                "Command Log",
                "Every Git command Bonsai ran, with its full output.",
                LucideIcon::ScrollText,
            ),
            tool(
                "repository.readable-diffs",
                "Readable Diffs",
                "Show binary plists, .strings files, documents and databases as text in diffs.",
                LucideIcon::FileText,
            ),
        ],
    ),
    (
        "Recover",
        "Get back work that seems lost.",
        &[
            tool(
                "view.reflog",
                "Recover Lost Commits",
                "Every place HEAD has been, so a reset, rebase or deleted branch can be undone.",
                LucideIcon::ArchiveArrowUp,
            ),
            tool(
                "repository.restore-deleted",
                "Restore Deleted Files",
                "Bring back files a past commit removed.",
                LucideIcon::FileClock,
            ),
            tool(
                "repository.local-history",
                "Local History",
                "Get back uncommitted work from the snapshots Bonsai keeps while a repository is open.",
                LucideIcon::FileClock,
            ),
            tool(
                "repository.lost-files",
                "Recover Lost Files",
                "Staged changes a reset or discard threw away before they were committed.",
                LucideIcon::FileQuestionMark,
            ),
            tool(
                "app.only-here",
                "What's Only on This Mac",
                "Commits, stashes and changes in your repositories that no remote has yet.",
                LucideIcon::Laptop,
            ),
            tool(
                "repository.bisect",
                "Find a Bad Commit",
                "Binary-search history for the commit that broke something.",
                LucideIcon::Crosshair,
            ),
            tool(
                "repository.check-connection",
                "Check Connection",
                "Why fetch or push can't reach a remote: its name, the network, a proxy, a certificate or your sign-in.",
                LucideIcon::Globe,
            ),
            tool(
                "repository.check",
                "Check for Damage",
                "Find missing or corrupt objects, as after a disk error or an interrupted copy.",
                LucideIcon::ShieldCheck,
            ),
            tool(
                "repository.anonymized-copy",
                "Save Anonymized Copy",
                "The same history with every name, message, path and file replaced, to share in a bug report.",
                LucideIcon::VenetianMask,
            ),
            tool(
                "repository.save-bundle",
                "Save as Bundle",
                "Back up every local branch and tag in one file, or move the repository without a server.",
                LucideIcon::Package,
            ),
            tool(
                "repository.save-bundle-since",
                "Save New Commits as Bundle",
                "Only what's new since the last bundle, small enough to send often.",
                LucideIcon::PackagePlus,
            ),
            tool(
                "repository.fetch-bundle",
                "Fetch from Bundle",
                "Bring in a bundle's branches and tags, as from a remote named bundle.",
                LucideIcon::PackageOpen,
            ),
        ],
    ),
    (
        "Rewrite and secure",
        "Change history safely, with a backup first.",
        &[
            tool(
                "repository.scan-history",
                "Find Secrets and Large Files",
                "Scan every commit for credentials, .env files and big blobs.",
                LucideIcon::ShieldExclamationPoint,
            ),
            tool(
                "repository.purge",
                "Purge from History",
                "Remove a file, such as a leaked .env, from every commit.",
                LucideIcon::Eraser,
            ),
            tool(
                "repository.fix-authors",
                "Fix Authors in History",
                "Change a name or email on every commit, such as a work email in a personal project.",
                LucideIcon::UserPen,
            ),
            tool(
                "repository.move-into-lfs",
                "Move Files into Git LFS",
                "Store big files already in history, such as *.psd, with Git LFS so clones get smaller.",
                LucideIcon::HardDriveUpload,
            ),
            tool(
                "repository.sync-tags",
                "Sync Tags",
                "Push the tags only you have and fetch the ones only the remote has, leaving clashing ones alone.",
                LucideIcon::Tags,
            ),
            tool(
                "repository.last-pull",
                "What the Last Pull Brought In",
                "See the commits your last pull added to this branch, without your own work mixed in.",
                LucideIcon::ArrowDownToLine,
            ),
            tool(
                "repository.split-folder",
                "Split Folder into New Repository",
                "Make a repository from one folder, keeping only the commits that touched it.",
                LucideIcon::FolderOutput,
            ),
            tool(
                "repository.absorb",
                "Absorb Staged Changes",
                "Fold staged fixes into the earlier commits they belong to.",
                LucideIcon::Combine,
            ),
            tool(
                "repository.apply-patch",
                "Apply Patch",
                "Apply a .patch or .diff file, or a mailbox of commits.",
                LucideIcon::FileDiff,
            ),
        ],
    ),
    (
        "Tidy up",
        "Keep the repository small and the branch list short.",
        &[
            tool(
                "repository.clean-up-branches",
                "Clean Up Branches",
                "Delete branches that are merged or gone from the remote.",
                LucideIcon::GitBranch,
            ),
            tool(
                "repository.remove-ignored",
                "Remove Ignored Files",
                "Free disk space taken by build output, caches and dependencies.",
                LucideIcon::BrushCleaning,
            ),
            tool(
                "repository.optimize",
                "Optimize Repository",
                "Pack objects so Git stays fast, and download what a partial clone left on the server.",
                LucideIcon::Gauge,
            ),
            tool(
                "repository.prepare-offline",
                "Get Ready to Work Offline",
                "Download new commits, older history, file versions, Git LFS files and submodules before you lose the connection.",
                LucideIcon::WifiOff,
            ),
        ],
    ),
    (
        "Workflow",
        "Structure how branches move.",
        &[
            tool(
                "repository.git-flow",
                "Git Flow",
                "Start and finish feature, release and hotfix branches.",
                LucideIcon::Workflow,
            ),
            tool(
                "repository.export-rules",
                "Export Rules",
                "Choose what exported archives and source downloads leave out, and fill in version details.",
                LucideIcon::FileArchive,
            ),
            tool(
                "repository.find-duplicates",
                "Find Duplicate Commits",
                "Find changes the current branch has twice, often from pulling after a rebase, and take the copies out.",
                LucideIcon::CopyMinus,
            ),
            tool(
                "repository.test-commits",
                "Test Every Commit",
                "Run your build or tests on each commit of a branch before you push, so every commit works.",
                LucideIcon::ListChecks,
            ),
            tool(
                "repository.learn-resolutions",
                "Learn Resolutions from Past Merges",
                "Have Git remember how past merges resolved conflicts, so they resolve themselves next time.",
                LucideIcon::GitMergeConflict,
            ),
            tool(
                "repository.stash",
                "Stash Changes",
                "Set your changes aside and come back to them later.",
                LucideIcon::Archive,
            ),
            tool(
                "repository.add-submodule",
                "Add Submodule",
                "Nest another repository inside this one.",
                LucideIcon::FolderTree,
            ),
            tool(
                "repository.subtrees",
                "Subtrees",
                "Keep another repository's files in a folder, with its history, and pull or push its changes.",
                LucideIcon::FolderGit2,
            ),
            tool(
                "repository.settings",
                "Repository Settings",
                "Identity, signing, hooks, LFS, sparse checkout and maintenance.",
                LucideIcon::Settings2,
            ),
            tool(
                "repository.git-settings",
                "Git Settings",
                "Every setting Git uses here, where it's written, and aliases.",
                LucideIcon::FileCog,
            ),
        ],
    ),
    (
        "Collaborate",
        "Work with GitHub, GitLab, Bitbucket, Gitea and Azure DevOps.",
        &[
            hosted(
                "repository.create-pull-request",
                "New Pull Request",
                "Open a pull request for the current branch.",
                LucideIcon::GitPullRequestCreate,
            ),
            hosted(
                "repository.new-issue",
                "New Issue",
                "Report a bug or ask for a feature.",
                LucideIcon::CircleDot,
            ),
            hosted(
                "repository.fork",
                "Fork Repository",
                "Make your own copy to contribute from.",
                LucideIcon::GitFork,
            ),
            tool(
                "repository.publish",
                "Publish Repository",
                "Put this repository on GitHub, GitLab, Bitbucket or Gitea.",
                LucideIcon::CloudUpload,
            ),
            tool(
                "app.accounts",
                "Accounts",
                "Sign in to the services you push to.",
                LucideIcon::KeyRound,
            ),
        ],
    ),
    (
        "Open elsewhere",
        "Hand off to the tools you already use.",
        &[
            tool(
                "repository.terminal",
                "Open in Terminal",
                "A shell in the repository's folder.",
                LucideIcon::SquareTerminal,
            ),
            tool(
                "repository.editor",
                "Open in Editor",
                "The repository in your code editor.",
                LucideIcon::Code,
            ),
            tool(
                "repository.reveal",
                "Show in Finder",
                "The repository's folder.",
                LucideIcon::FolderOpen,
            ),
            hosted(
                "repository.open-web",
                "Open in Browser",
                "The repository on its website.",
                LucideIcon::Globe,
            ),
        ],
    ),
];

#[cfg(test)]
/// Every tool's command, for the tests.
fn tool_commands() -> impl Iterator<Item = &'static str> {
    GROUPS
        .iter()
        .flat_map(|(_, _, tools)| tools.iter().map(|tool| tool.command))
}

/// The line under the page title, with the palette's shortcut written the way
/// `os` writes it.
fn subtitle(repository: &str, os: OperatingSystem) -> String {
    format!(
        "Everything Bonsai can do with {repository} beyond committing and syncing. Every tool is also in the command palette ({}).",
        format_shortcut("secondary-k", os)
    )
}

/// The Tools page for the repository called `repository`. `hosted` says
/// whether it has a remote on a service Bonsai can talk to.
/// The Tools page; `hidden` commands don't apply to this repository's host.
pub fn render(
    repository: SharedString,
    hosted: bool,
    hidden: &[&str],
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = UiTheme::read(cx).clone();
    let c = theme.colors;
    let mut page = div()
        .w_full()
        .max_w(px(1040.))
        .mx_auto()
        .px(px(32.))
        .py(px(28.))
        .flex()
        .flex_col()
        .gap(px(28.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_xl()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("Tools"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(subtitle(&repository, cx.platform_info().os)),
                ),
        );
    for (group_index, (name, blurb, tools)) in GROUPS.iter().enumerate() {
        let mut grid = div().flex().flex_wrap().gap(px(12.));
        for (index, tool) in tools.iter().enumerate() {
            let Some(command) = commands::find(tool.command) else {
                continue;
            };
            if hidden.contains(&tool.command) {
                continue;
            }
            let available = hosted || !tool.hosted;
            let action = command.action;
            let keys = command.keys.first().copied();
            grid = grid.child(
                div()
                    .id(("tools.card", group_index * 100 + index))
                    .w(px(312.))
                    .min_h(px(92.))
                    .flex()
                    .gap(px(12.))
                    .p(px(14.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(c.border)
                    .bg(c.card)
                    .when(available, |card| {
                        card.cursor_pointer()
                            .hover(|style| style.bg(c.accent).border_color(c.ring))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(action(), cx);
                            })
                    })
                    .when(!available, |card| card.opacity(0.5))
                    .child(
                        div()
                            .flex_none()
                            .size(px(32.))
                            .rounded(px(8.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(c.accent)
                            .child(lucide(tool.icon).size(px(16.)).text_color(c.primary)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(tool.title),
                                    )
                                    .when_some(keys, |row, keys| row.child(Kbd::shortcut(keys))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(px(17.))
                                    .text_color(c.muted_foreground)
                                    .child(if available {
                                        tool.description
                                    } else {
                                        "Needs a remote on GitHub, GitLab, Bitbucket, Gitea or Azure DevOps."
                                    }),
                            ),
                    ),
            );
        }
        page = page.child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(*name),
                        )
                        .child(div().text_xs().text_color(c.muted_foreground).child(*blurb)),
                )
                .child(grid),
        );
    }
    div()
        .id("tools.scroll")
        .size_full()
        .overflow_y_scroll()
        .bg(c.background)
        .child(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_writes_the_palette_shortcut_for_the_platform() {
        assert!(subtitle("orchard", OperatingSystem::Mac).ends_with("command palette (⌘K)."));
        assert!(subtitle("orchard", OperatingSystem::Linux).ends_with("command palette (Ctrl+K)."));
    }

    #[test]
    fn every_tool_runs_a_real_command() {
        for command in tool_commands() {
            assert!(
                commands::find(command).is_some(),
                "{command} is not a command"
            );
        }
    }
}
