//! The command palette's items: what to do next for the repository as it
//! is now, then every command, grouped by what it's for, each with an icon
//! and, for the less obvious ones, a line on what it does.

use bonsai_git::{ChangeKind, Head, Snapshot};
use gpui_icons::LucideIcon;

use super::tools_hub;
use crate::words::plural;
use crate::{commands::COMMANDS, ui::command::CommandItem};

/// The prefix of a suggestion's palette value; the rest is the command's ID.
pub const SUGGESTED: &str = "suggest:";

/// One suggestion: the command it runs and what it says it will do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub command: &'static str,
    pub label: String,
}

fn suggest(command: &'static str, label: impl Into<String>) -> Suggestion {
    Suggestion {
        command,
        label: label.into(),
    }
}

/// What's worth doing next with the repository in `snapshot`, most pressing
/// first. `hosted` says whether it has a remote on a service Bonsai can talk
/// to.
#[must_use]
pub fn suggestions(snapshot: Option<&Snapshot>, hosted: bool) -> Vec<Suggestion> {
    let Some(snapshot) = snapshot else {
        return vec![
            suggest("file.open", "Open a repository on this Mac"),
            suggest("file.clone", "Clone a repository"),
            suggest("file.new", "Start a new repository"),
        ];
    };
    let mut out = Vec::new();
    let conflicts = snapshot
        .changes
        .iter()
        .filter(|c| matches!(c.kind, ChangeKind::Conflicted(_)))
        .count();
    let staged = snapshot.changes.iter().filter(|c| c.is_staged()).count();
    let changes = snapshot.changes.len();
    if conflicts > 0 {
        out.push(suggest(
            "view.changes",
            format!("Resolve {}", plural(conflicts, "conflict", "conflicts")),
        ));
    }
    if staged > 0 {
        out.push(suggest(
            "repository.commit",
            format!("Commit {}", plural(staged, "staged file", "staged files")),
        ));
    } else if changes > 0 {
        out.push(suggest(
            "view.changes",
            format!("Review {}", plural(changes, "change", "changes")),
        ));
    }
    let branch = match &snapshot.head {
        Head::Branch { name, .. } => snapshot.branches.iter().find(|b| b.name == *name),
        Head::Detached { .. } => None,
    };
    match branch.and_then(|b| b.upstream.as_ref()) {
        Some(upstream) => {
            if upstream.behind > 0 {
                out.push(suggest(
                    "repository.pull",
                    format!(
                        "Pull {} from {}",
                        plural(upstream.behind as usize, "commit", "commits"),
                        upstream.name
                    ),
                ));
            }
            // Where it pushes, which for a fork isn't the upstream.
            let pushes_to = branch.and_then(|b| b.push.as_ref());
            let (ahead, to) = match pushes_to {
                Some(push) => (
                    push.tracking.as_ref().map_or(upstream.ahead, |t| t.ahead),
                    format!("{}/{}", push.remote, push.branch),
                ),
                None => (upstream.ahead, upstream.name.clone()),
            };
            if ahead > 0 {
                out.push(suggest(
                    "repository.push",
                    format!(
                        "Push {} to {}",
                        plural(ahead as usize, "commit", "commits"),
                        to
                    ),
                ));
            }
        }
        None if branch.is_some() && !snapshot.remotes.is_empty() => {
            out.push(suggest(
                "repository.push",
                format!(
                    "Push {} to the remote for the first time",
                    branch.map_or("", |b| b.name.as_str())
                ),
            ));
        }
        None => {}
    }
    if snapshot.remotes.is_empty() {
        out.push(suggest("repository.publish", "Publish this repository"));
    } else if hosted
        && branch
            .is_some_and(|b| !matches!(b.name.as_str(), "main" | "master" | "develop" | "trunk"))
    {
        out.push(suggest(
            "repository.create-pull-request",
            "Open a pull request for this branch",
        ));
    }
    out.push(suggest("repository.switch-branch", "Switch branch"));
    out.push(suggest("repository.new-branch", "Start a new branch"));
    out.push(suggest("view.tools", "See everything Bonsai can do"));
    out
}

/// What to do once every conflict of the operation in progress is resolved.
#[must_use]
pub fn continue_suggestion(snapshot: Option<&Snapshot>) -> Suggestion {
    use bonsai_git::InProgress;
    suggest(
        "repository.continue",
        match snapshot.and_then(|s| s.operation) {
            Some(InProgress::Merge) => "Finish the merge",
            Some(InProgress::Rebase) => "Continue the rebase",
            Some(InProgress::ApplyMailbox) => "Continue applying patches",
            Some(InProgress::CherryPick) => "Continue the cherry-pick",
            Some(InProgress::Revert) => "Continue the revert",
            Some(InProgress::Bisect) | None => "Continue",
        },
    )
}

/// The icon a command shows in the palette.
#[must_use]
pub fn command_icon(id: &str) -> Option<LucideIcon> {
    if let Some(tool) = tools_hub::GROUPS
        .iter()
        .flat_map(|(_, _, tools)| tools.iter())
        .find(|tool| tool.command == id)
    {
        return Some(tool.icon);
    }
    Some(match id {
        "file.open" => LucideIcon::FolderOpen,
        "file.new" => LucideIcon::FolderPlus,
        "file.clone" => LucideIcon::Download,
        "file.new-tab" => LucideIcon::Plus,
        "file.close-tab" => LucideIcon::X,
        "edit.undo" => LucideIcon::Undo2,
        "edit.redo" => LucideIcon::Redo2,
        "edit.find" => LucideIcon::Search,
        "repository.stage-all" => LucideIcon::ListPlus,
        "repository.unstage-all" => LucideIcon::ListMinus,
        "repository.discard-all" => LucideIcon::Trash2,
        "repository.amend" => LucideIcon::Pencil,
        "repository.merge" => LucideIcon::GitMerge,
        "repository.rebase" => LucideIcon::GitPullRequestArrow,
        "repository.new-tag" => LucideIcon::Tag,
        "repository.add-remote" => LucideIcon::CloudCog,
        "repository.apply-latest-stash" => LucideIcon::PackageOpen,
        "repository.continue" => LucideIcon::Play,
        "repository.skip" => LucideIcon::SkipForward,
        "repository.abort" => LucideIcon::CircleX,
        "view.toggle-sidebar" => LucideIcon::PanelLeft,
        "view.changes" => LucideIcon::FilePen,
        "view.history" => LucideIcon::GitGraph,
        "view.files" => LucideIcon::FolderTree,
        "view.go-to-file" => LucideIcon::FileSearch,
        "view.tools" => LucideIcon::LayoutGrid,
        "view.pull-requests" => LucideIcon::GitPullRequest,
        "view.issues" => LucideIcon::CircleDot,
        "view.runs" => LucideIcon::Workflow,
        "view.inbox" => LucideIcon::Inbox,
        "view.releases" => LucideIcon::Package,
        "repository.commit" => LucideIcon::GitCommitHorizontal,
        "repository.commit-push" => LucideIcon::ArrowUpFromLine,
        "repository.fetch" | "repository.refresh" => LucideIcon::RefreshCw,
        "repository.pull" => LucideIcon::ArrowDown,
        "repository.push" => LucideIcon::ArrowUp,
        "repository.switch-branch" => LucideIcon::GitBranch,
        "repository.new-branch" => LucideIcon::GitBranchPlus,
        "repository.copy-path" => LucideIcon::Copy,
        "file.clear-recents" => LucideIcon::Trash,
        "app.settings" => LucideIcon::Settings,
        "app.about" | "help.release-notes" => LucideIcon::Sparkles,
        "app.check-updates" => LucideIcon::CircleArrowDown,
        "help.shortcuts" => LucideIcon::Keyboard,
        "help.report-issue" => LucideIcon::Bug,
        "window.zoom" | "window.full-screen" => LucideIcon::AppWindow,
        "window.next-tab" => LucideIcon::ArrowRight,
        "window.previous-tab" => LucideIcon::ArrowLeft,
        _ => return None,
    })
}

/// Where a command's palette group sorts: the daily loop first, the app
/// itself last.
fn group_rank(group: &str) -> u8 {
    match group {
        "Repository" => 1,
        "View" => 0,
        "Edit" => 2,
        "Window" => 3,
        "Help" => 4,
        _ => 5,
    }
}

/// The heading a command's group shows in the palette.
fn group_title(group: &'static str) -> &'static str {
    match group {
        "View" => "Go to",
        "Repository" => "Actions",
        "Bonsai" => "App",
        other => other,
    }
}

/// The palette's items: `suggested` under Suggested, then every command
/// but the `hidden` ones.
#[must_use]
pub fn items(suggested: &[Suggestion], hidden: &[&str]) -> Vec<CommandItem> {
    let mut out: Vec<CommandItem> = suggested
        .iter()
        .filter_map(|suggestion| {
            let command = crate::commands::find(suggestion.command)?;
            let mut item = CommandItem::new(
                format!("{SUGGESTED}{}", command.id),
                suggestion.label.clone(),
            )
            .group("Suggested")
            .keywords(command.keywords.iter().copied().chain([command.label]));
            if let Some(icon) = command_icon(command.id) {
                item = item.icon(icon);
            }
            if let Some(keys) = command.keys.first() {
                item = item.shortcut(*keys);
            }
            Some(item)
        })
        .collect();
    let mut commands: Vec<_> = COMMANDS
        .iter()
        .filter(|c| c.palette && !hidden.contains(&c.id))
        .collect();
    commands.sort_by_key(|c| group_rank(c.group));
    let descriptions = |id: &str| {
        tools_hub::GROUPS
            .iter()
            .flat_map(|(_, _, tools)| tools.iter())
            .find(|tool| tool.command == id)
            .map(|tool| tool.description)
    };
    out.extend(commands.into_iter().map(|command| {
        let mut item = CommandItem::new(command.id, command.label)
            .group(group_title(command.group))
            .keywords(
                command
                    .keywords
                    .iter()
                    .copied()
                    .chain(descriptions(command.id)),
            );
        if let Some(icon) = command_icon(command.id) {
            item = item.icon(icon);
        }
        if let Some(keys) = command.keys.first() {
            item = item.shortcut(*keys);
        }
        item
    }));
    out
}

/// The prefix of a custom command's palette value, before its index in
/// the settings.
pub const CUSTOM: &str = "custom-command:";

/// The prefix of a Git alias's palette value; the alias's name follows.
pub const ALIAS: &str = "git-alias:";

/// Palette items that run the repository's Git aliases, `(name,
/// definition)`.
#[must_use]
pub fn alias_items(aliases: &[(String, String)]) -> Vec<CommandItem> {
    aliases
        .iter()
        .map(|(name, definition)| {
            CommandItem::new(format!("{ALIAS}{name}"), format!("git {name}"))
                .group("Git Aliases")
                .keywords(["alias".to_owned(), definition.clone()])
                .icon(LucideIcon::SquareTerminal)
        })
        .collect()
}

/// The Repository custom commands, under their own heading.
#[must_use]
pub fn custom_items(commands: &[crate::custom_commands::CustomCommand]) -> Vec<CommandItem> {
    commands
        .iter()
        .enumerate()
        .filter(|(_, command)| command.target == crate::custom_commands::CommandTarget::Repository)
        .map(|(i, command)| {
            CommandItem::new(format!("{CUSTOM}{i}"), command.name.clone())
                .group("Custom Commands")
                .keywords([command.command.clone()])
                .icon(LucideIcon::SquareTerminal)
        })
        .collect()
}

/// The command a palette value runs.
#[must_use]
pub fn command_id(value: &str) -> &str {
    value.strip_prefix(SUGGESTED).unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_run_real_commands() {
        for suggestion in suggestions(None, false) {
            assert!(crate::commands::find(suggestion.command).is_some());
        }
    }

    #[test]
    fn values_map_back_to_commands() {
        assert_eq!(command_id("suggest:repository.pull"), "repository.pull");
        assert_eq!(command_id("repository.pull"), "repository.pull");
    }

    #[test]
    fn every_palette_command_is_listed_once_outside_suggested() {
        let all = items(&[], &[]);
        let count = COMMANDS.iter().filter(|c| c.palette).count();
        assert_eq!(all.len(), count);
        let without = items(&[], &["repository.new-issue"]);
        assert_eq!(without.len(), count - 1);
        assert!(
            without
                .iter()
                .all(|item| item.value != "repository.new-issue")
        );
    }
}
