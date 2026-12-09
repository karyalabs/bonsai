//! Custom commands: shell commands the person adds to Bonsai's menus, run in
//! the repository with what they were chosen on in environment variables.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// What a custom command is run on, which decides the menu it's in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandTarget {
    /// The command palette.
    #[default]
    Repository,
    /// A commit's menu in History; `$BONSAI_COMMIT` is its full hash.
    Commit,
    /// A branch's menu in the sidebar; `$BONSAI_BRANCH` is its name.
    Branch,
    /// A file's menu in Changes and Files; `$BONSAI_FILE` is its path from
    /// the repository's folder.
    File,
}

impl CommandTarget {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Repository, "Repository"),
        (Self::Commit, "Commit"),
        (Self::Branch, "Branch"),
        (Self::File, "File"),
    ];
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomCommand {
    pub name: String,
    pub command: String,
    pub target: CommandTarget,
}

/// What a command was chosen on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandSubject {
    Repository,
    Commit(String),
    Branch(String),
    File(String),
}

/// The tail of a command's output shown when it fails.
const OUTPUT_LINES: usize = 12;

/// Runs `command` with the person's shell in `root`, with the subject in
/// `$BONSAI_COMMIT`, `$BONSAI_BRANCH` or `$BONSAI_FILE` and the folder in
/// `$BONSAI_REPOSITORY`. Values go in the environment, never into the
/// command's text, so a branch or file name can't run as shell code.
///
/// # Errors
/// When the shell can't start, or the command fails: the error names it
/// and ends with the last lines of its output.
pub fn run(command: &CustomCommand, subject: &CommandSubject, root: &Path) -> Result<(), String> {
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let mut process = std::process::Command::new(&shell);
    // A login shell, so a Mac app started from the Dock sees the PATH the
    // person's terminal does.
    process
        .arg("-l")
        .arg("-c")
        .arg(&command.command)
        .current_dir(root)
        .env("BONSAI_REPOSITORY", root)
        .stdin(std::process::Stdio::null());
    for name in ["BONSAI_COMMIT", "BONSAI_BRANCH", "BONSAI_FILE"] {
        process.env_remove(name);
    }
    match subject {
        CommandSubject::Repository => {}
        CommandSubject::Commit(oid) => {
            process.env("BONSAI_COMMIT", oid);
        }
        CommandSubject::Branch(name) => {
            process.env("BONSAI_BRANCH", name);
        }
        CommandSubject::File(path) => {
            process.env("BONSAI_FILE", path);
        }
    }
    let output = process.output().map_err(|error| {
        format!(
            "Bonsai couldn't start {} to run \u{201c}{}\u{201d}: {error}",
            Path::new(&shell).display(),
            command.name
        )
    })?;
    if output.status.success() {
        return Ok(());
    }
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(OUTPUT_LINES)..].join("\n");
    let status = output.status.code().map_or_else(
        || "was stopped".to_owned(),
        |code| format!("exited with {code}"),
    );
    Err(if tail.is_empty() {
        format!("\u{201c}{}\u{201d} {status}.", command.name)
    } else {
        format!("\u{201c}{}\u{201d} {status}.\n\n{tail}", command.name)
    })
}

/// Runs `command` on `subject` in `model`'s repository, as one of its
/// operations: it shows as running, its failure as an error, and the
/// repository is read again afterwards in case it changed anything.
pub fn run_in(
    model: &gpui_kit::Entity<crate::repository::RepositoryModel>,
    command: CustomCommand,
    subject: CommandSubject,
    cx: &mut gpui_kit::App,
) {
    model.update(cx, |model, cx| {
        model.run_read_only(
            format!("Run {}", command.name),
            move |repository| {
                run(&command, &subject, repository.root()).map_err(bonsai_git::Error::Refused)
            },
            cx,
        );
    });
}

/// A "Custom Commands" submenu of the commands for `target`, run on
/// `subject`; `None` when there are none.
#[must_use]
pub fn submenu(
    target: CommandTarget,
    subject: &CommandSubject,
    model: &gpui_kit::WeakEntity<crate::repository::RepositoryModel>,
    cx: &gpui_kit::App,
) -> Option<crate::ui::menu::MenuItem> {
    let commands = for_target(&crate::settings::get(cx).custom_commands, target);
    if commands.is_empty() {
        return None;
    }
    let items = commands.into_iter().enumerate().map(|(i, command)| {
        let subject = subject.clone();
        let model = model.clone();
        crate::ui::menu::MenuItem::new(
            gpui_kit::SharedString::from(format!("custom-command.{i}")),
            command.name.clone(),
        )
        .icon(gpui_icons::LucideIcon::SquareTerminal)
        .on_click(move |_, _, cx| {
            if let Some(model) = model.upgrade() {
                run_in(&model, command.clone(), subject.clone(), cx);
            }
        })
    });
    Some(
        crate::ui::menu::MenuItem::submenu("custom-commands", "Custom Commands", items)
            .icon(gpui_icons::LucideIcon::SquareTerminal),
    )
}

/// The commands for `target`, in the order they were added.
#[must_use]
pub fn for_target(commands: &[CustomCommand], target: CommandTarget) -> Vec<CustomCommand> {
    commands
        .iter()
        .filter(|command| command.target == target)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(text: &str) -> CustomCommand {
        CustomCommand {
            name: "Check".to_owned(),
            command: text.to_owned(),
            target: CommandTarget::Branch,
        }
    }

    #[test]
    fn passes_the_subject_in_the_environment_not_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let name = "x; touch pwned".to_owned();
        let run_it = command(&format!(
            "printf %s \"$BONSAI_BRANCH\" > '{}'",
            out.display()
        ));
        run(&run_it, &CommandSubject::Branch(name.clone()), dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), name);
        assert!(!dir.path().join("pwned").exists());
    }

    #[test]
    fn a_failure_names_the_command_and_shows_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let error = run(
            &command("echo checking; echo broke >&2; exit 3"),
            &CommandSubject::Repository,
            dir.path(),
        )
        .unwrap_err();
        assert!(
            error.starts_with("\u{201c}Check\u{201d} exited with 3."),
            "{error}"
        );
        assert!(
            error.contains("checking") && error.contains("broke"),
            "{error}"
        );
    }
}
