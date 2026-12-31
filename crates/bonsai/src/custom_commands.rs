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
    /// A local branch's menu in the sidebar; `$BONSAI_BRANCH` is its name.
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
/// How much of the end of a command's output is read back.
const OUTPUT_BYTES: u64 = 16 * 1024;

/// The shell and its flags for a command: the person's own zsh or bash as
/// an interactive login shell, so it sees the PATH their terminal does
/// (nvm, pyenv and Homebrew are often set up in .zshrc); anything else
/// runs it with /bin/sh.
pub(crate) fn shell() -> (std::ffi::OsString, &'static [&'static str]) {
    let shell = std::env::var_os("SHELL").filter(|shell| !shell.is_empty());
    let name = shell
        .as_ref()
        .and_then(|shell| Path::new(shell).file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("");
    match (shell.clone(), name) {
        (Some(shell), "zsh" | "bash") => (shell, &["-l", "-i", "-c"]),
        _ => ("/bin/sh".into(), &["-c"]),
    }
}

/// Runs `command` with the person's shell in `root`, with the subject in
/// `$BONSAI_COMMIT`, `$BONSAI_BRANCH` or `$BONSAI_FILE` and the folder in
/// `$BONSAI_REPOSITORY`. Values go in the environment, never into the
/// command's text, so a branch or file name can't run as shell code.
/// Returns once the shell exits, even if it left something running in the
/// background.
///
/// # Errors
/// When the shell can't start, or the command fails: the error names it
/// and ends with the last lines of its output.
pub fn run(command: &CustomCommand, subject: &CommandSubject, root: &Path) -> Result<(), String> {
    let mut env: Vec<(&str, String)> = Vec::new();
    match subject {
        CommandSubject::Repository => {}
        CommandSubject::Commit(oid) => env.push(("BONSAI_COMMIT", oid.clone())),
        CommandSubject::Branch(name) => env.push(("BONSAI_BRANCH", name.clone())),
        CommandSubject::File(path) => {
            // A name like -rf would read as an option to most tools.
            let path = if path.starts_with('-') {
                format!("./{path}")
            } else {
                path.clone()
            };
            env.push(("BONSAI_FILE", path));
        }
    }
    let ran = capture(
        &command.name,
        &command.command,
        &env,
        root,
        OUTPUT_BYTES,
        None,
    )?;
    if ran.success {
        return Ok(());
    }
    let lines: Vec<&str> = ran
        .output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(OUTPUT_LINES)..].join("\n");
    let status = ran.status_words();
    Err(if tail.is_empty() {
        format!("\u{201c}{}\u{201d} {status}.", command.name)
    } else {
        format!("\u{201c}{}\u{201d} {status}.\n\n{tail}", command.name)
    })
}

/// What a shell command did, from [`capture`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captured {
    pub success: bool,
    /// Its exit code; `None` when it was stopped by a signal.
    pub code: Option<i32>,
    /// The end of what it printed, both streams in order.
    pub output: String,
    /// Whether it printed more than `output` holds.
    pub truncated: bool,
}

impl Captured {
    /// `exited with 3`, or `was stopped`.
    #[must_use]
    pub fn status_words(&self) -> String {
        self.code.map_or_else(
            || "was stopped".to_owned(),
            |code| format!("exited with {code}"),
        )
    }
}

/// Runs `text` with the person's shell (see [`shell`]) in `root`, with
/// `env` added and the folder in `$BONSAI_REPOSITORY`, keeping the last
/// `limit` bytes of its output. `name` names it in errors. A `cancel`
/// stops it and everything it started.
///
/// # Errors
/// When the shell can't start, or it was cancelled.
pub fn capture(
    name: &str,
    text: &str,
    env: &[(&str, String)],
    root: &Path,
    limit: u64,
    cancel: Option<&bonsai_git::CancelToken>,
) -> Result<Captured, String> {
    let (shell, flags) = shell();
    capture_with(&shell, flags, name, text, env, root, limit, cancel)
}

/// [`capture`] with `shell` and its `flags`.
#[allow(clippy::too_many_arguments)]
fn capture_with(
    shell: &std::ffi::OsStr,
    flags: &[&str],
    name: &str,
    text: &str,
    env: &[(&str, String)],
    root: &Path,
    limit: u64,
    cancel: Option<&bonsai_git::CancelToken>,
) -> Result<Captured, String> {
    // An interactive shell reads the person's startup files first, and
    // what those print (a greeting, a completion that didn't load) isn't
    // the command's output. The command starts by printing a line only
    // this run knows, and what's before it is left out.
    let mark = format!(
        "bonsai-ran-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let text = &format!("printf '\\n%s\\n' {mark}\n{text}");
    // Output goes to a file rather than a pipe: a child the command leaves
    // running would hold a pipe open, and reading it would wait for that.
    let log_path = std::env::temp_dir().join(format!(
        "bonsai-command-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let failed =
        |error: std::io::Error| format!("Bonsai couldn't run \u{201c}{name}\u{201d}: {error}");
    let log = std::fs::File::create(&log_path).map_err(failed)?;
    let log_err = log.try_clone().map_err(failed)?;
    let mut process = std::process::Command::new(shell);
    process
        .args(flags)
        .arg(text)
        .current_dir(root)
        .env("BONSAI_REPOSITORY", root)
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log_err);
    // Bonsai started from a Git hook or a rebase would pass these on, and
    // the command's Git would work on the wrong repository.
    for name in [
        "BONSAI_COMMIT",
        "BONSAI_BRANCH",
        "BONSAI_FILE",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        process.env_remove(name);
    }
    for (key, value) in env {
        process.env(key, value);
    }
    // Its own process group, so a cancel stops what it started too.
    bonsai_git::shell_process_group(&mut process);
    let status = process.spawn().and_then(|mut child| {
        loop {
            if cancel.is_some_and(bonsai_git::CancelToken::is_cancelled) {
                bonsai_git::kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "stopped",
                ));
            }
            match child.try_wait()? {
                Some(status) => return Ok(status),
                None => std::thread::sleep(std::time::Duration::from_millis(40)),
            }
        }
    });
    let (output, truncated) = read_tail(&log_path, limit);
    let output = bonsai_git::plain_text(after_startup(&output, &mark));
    let _ = std::fs::remove_file(&log_path);
    if status
        .as_ref()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::Interrupted)
    {
        return Err(format!("Stopped \u{201c}{name}\u{201d}."));
    }
    let status = status.map_err(|error| {
        format!(
            "Bonsai couldn't start {} to run \u{201c}{name}\u{201d}: {error}",
            Path::new(shell).display(),
        )
    })?;
    Ok(Captured {
        success: status.success(),
        code: status.code(),
        output,
        truncated,
    })
}

/// What a command printed: `output` after the line holding `mark`, which
/// the command prints as it starts. Without that line (the shell stopped
/// in a startup file, or so much was printed that the line is gone) all
/// of it, less what bash always says with no terminal.
fn after_startup<'a>(output: &'a str, mark: &str) -> &'a str {
    let line = format!("\n{mark}\n");
    // Output cut to its end can start with the line itself.
    if let Some(rest) = output.strip_prefix(&line[1..]) {
        return rest;
    }
    output.find(&line).map_or_else(
        || bonsai_git::without_shell_noise(output),
        |at| &output[at + line.len()..],
    )
}

/// The last `limit` bytes of the file at `path`, from a line start, and
/// whether that's less than all of it.
fn read_tail(path: &Path, limit: u64) -> (String, bool) {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return (String::new(), false);
    };
    let length = file.metadata().map_or(0, |m| m.len());
    let start = length.saturating_sub(limit);
    let _ = file.seek(SeekFrom::Start(start));
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    if start == 0 {
        return (text.into_owned(), false);
    }
    // The first line was cut, maybe mid-character; one long line keeps
    // what's left of it.
    let rest = text
        .split_once('\n')
        .map_or_else(|| text.trim_start_matches('\u{fffd}'), |(_, rest)| rest);
    (rest.to_owned(), true)
}

/// Runs `command` on `subject` in `model`'s repository, beside its
/// operations rather than in their queue, so a slow command doesn't hold up
/// Git. Its failure shows as an error, and the repository is read again
/// afterwards in case it changed anything.
pub fn run_in(
    model: &gpui_kit::Entity<crate::repository::RepositoryModel>,
    command: CustomCommand,
    subject: CommandSubject,
    cx: &mut gpui_kit::App,
) {
    model.update(cx, |model, cx| {
        let root = model.repository().root().to_path_buf();
        model.run_beside(
            format!("Run \u{201c}{}\u{201d}", command.name),
            move || run(&command, &subject, &root),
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
    fn leaves_out_what_the_shells_startup_files_print() {
        let dir = tempfile::tempdir().unwrap();
        let startup = dir.path().join("startup");
        std::fs::write(
            &startup,
            "echo welcome\necho 'command not found: compdef' >&2\n",
        )
        .unwrap();
        let ran = |text: &str| {
            capture_with(
                std::ffi::OsStr::new("/bin/bash"),
                &["--rcfile", startup.to_str().unwrap(), "-i", "-c"],
                "Check",
                text,
                &[],
                dir.path(),
                OUTPUT_BYTES,
                None,
            )
            .unwrap()
        };
        let both = ran("echo out; echo err >&2; sh -c 'exit 3'");
        assert_eq!(both.output, "out\nerr\n");
        assert_eq!(both.code, Some(3));
        assert_eq!(ran("true").output, "");
        // A command that prints more than is kept still shows its end.
        let long = ran("i=0; while [ $i -lt 5000 ]; do echo line; i=$((i+1)); done; echo end");
        assert!(long.truncated);
        assert!(long.output.ends_with("line\nend\n"), "{}", long.output);
        assert!(!long.output.contains("bonsai-ran"), "{}", long.output);
    }

    #[test]
    fn shows_everything_when_the_shell_stops_before_the_command() {
        assert_eq!(after_startup("welcome\n\nmark-1\nout\n", "mark-1"), "out\n");
        assert_eq!(after_startup("\nmark-1\n", "mark-1"), "");
        assert_eq!(after_startup("mark-1\nout\n", "mark-1"), "out\n");
        assert_eq!(
            after_startup("startup: syntax error\n", "mark-1"),
            "startup: syntax error\n"
        );
        assert_eq!(
            after_startup("bash: no job control in this shell\nx\n", "mark-1"),
            "x\n"
        );
    }

    #[test]
    fn returns_when_the_shell_does_even_with_a_child_left_running() {
        let dir = tempfile::tempdir().unwrap();
        let start = std::time::Instant::now();
        run(
            &command("sleep 5 & echo started"),
            &CommandSubject::Repository,
            dir.path(),
        )
        .unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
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
