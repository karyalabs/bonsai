//! Hook Doctor: runs a hook on demand, the way Git would, to see whether
//! it works from Bonsai: a hook that finds its tools in Terminal can fail
//! here, where a Mac app starts with a shorter `PATH`.

use std::time::{Duration, Instant};

use crate::{CancelToken, Hook, Repository, Result};

/// Hooks that can be tried without a real commit, push or checkout, with
/// the arguments Git would pass made up.
pub const TRIABLE_HOOKS: [&str; 8] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-push",
    "post-checkout",
    "post-merge",
    "pre-merge-commit",
];

/// The first Git with `git hook run`.
pub const HOOK_RUN_SINCE: crate::GitVersion = crate::GitVersion::new(2, 36, 0);

/// How long a stopped hook gets to put things back before it's killed.
const HOOK_GRACE: Duration = Duration::from_secs(5);

/// Why hook `name` can't be tried on its own: what it needs to run.
#[must_use]
pub fn needs_real(name: &str) -> &'static str {
    match name {
        "pre-rebase" | "post-rewrite" => "Runs only during a real rebase.",
        "applypatch-msg" | "pre-applypatch" | "post-applypatch" => {
            "Runs only while applying patches from email."
        }
        "pre-receive" | "update" | "proc-receive" | "post-receive" | "post-update"
        | "push-to-checkout" => "Runs only when something is pushed to this repository.",
        "reference-transaction" => "Runs only as Git changes branches and tags.",
        "pre-auto-gc" => "Runs only before Git tidies up on its own.",
        "sendemail-validate" => "Runs only when sending patches by email.",
        "fsmonitor-watchman" => "Runs only when Git asks a file watcher for changes.",
        _ => "Runs only during a real Git operation.",
    }
}

/// How long a tried hook may run before it's stopped.
const HOOK_TIMEOUT: Duration = Duration::from_secs(300);

/// What trying a hook did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookTrial {
    pub success: bool,
    /// Its exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    /// What it printed, both streams.
    pub output: String,
    pub took: Duration,
}

impl HookTrial {
    /// Whether it failed the way a missing program does: exit 127, a
    /// shell's "command not found", or a script whose interpreter isn't
    /// there.
    #[must_use]
    pub fn missing_program(&self) -> bool {
        !self.success
            && (self.code == Some(127)
                || self.output.lines().any(|line| {
                    let line = line.trim();
                    !line.starts_with("fatal:")
                        && !line.starts_with("error:")
                        && (line.contains("command not found")
                            || line.contains("bad interpreter")
                            || line.ends_with(": not found")
                            || (line.starts_with("env: ")
                                && line.ends_with("No such file or directory")))
                }))
    }
}

/// Trials so far, to name each one's message file.
static TRIALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Work trees with a hook being tried: one at a time each, since hooks
/// like lint-staged set changes aside and take the index.
static TRYING: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// A work tree marked as having a hook tried, until dropped.
struct Trying(std::path::PathBuf);

impl Trying {
    fn claim(root: &std::path::Path) -> Option<Self> {
        let mut trying = TRYING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if trying.iter().any(|busy| busy == root) {
            return None;
        }
        trying.push(root.to_owned());
        Some(Self(root.to_owned()))
    }
}

impl Drop for Trying {
    fn drop(&mut self) {
        TRYING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|busy| *busy != self.0);
    }
}

/// A file deleted when dropped.
struct MessageFile(std::path::PathBuf);

impl Drop for MessageFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Repository {
    /// The hooks Git would run here, from where it looks for them.
    ///
    /// # Errors
    /// When Git can't say where hooks are.
    pub fn hooks(&self) -> Result<Vec<Hook>> {
        let folder = self.hooks_dir()?;
        let mut hooks = crate::repo_settings::list_hooks(&folder);
        // Husky 9 points core.hooksPath at .husky/_, which has a stub for
        // every hook; only those with a script in .husky do anything.
        if folder.file_name().is_some_and(|name| name == "_")
            && let Some(husky) = folder
                .parent()
                .filter(|parent| parent.file_name().is_some_and(|name| name == ".husky"))
        {
            hooks.retain(|hook| husky.join(&hook.name).is_file());
        }
        Ok(hooks)
    }

    /// Runs hook `name` with `git hook run`, as Git would before a commit
    /// or push, with made-up arguments: a message file saying "Try the
    /// hook", the first remote for `pre-push` (with nothing to push), and
    /// HEAD for `post-checkout`. It runs for real, so a hook that formats
    /// files changes them.
    ///
    /// # Errors
    /// When Git can't start, or `cancel` stopped it.
    pub fn try_hook(&self, name: &str, cancel: Option<CancelToken>) -> Result<HookTrial> {
        if !TRIABLE_HOOKS.contains(&name) {
            return Err(crate::Error::Refused(format!(
                "Bonsai can't try the {name} hook on its own. {}",
                needs_real(name)
            )));
        }
        let git = self.git();
        if git.version() < HOOK_RUN_SINCE {
            return Err(crate::Error::GitTooOld {
                found: git.version(),
                required: HOOK_RUN_SINCE,
            });
        }
        let Some(_trying) = Trying::claim(self.root()) else {
            return Err(crate::Error::Refused(
                "Another hook is being tried in this repository. Try this one once it finishes."
                    .into(),
            ));
        };
        // Beside Git's own COMMIT_EDITMSG, one per trial, gone when done.
        let trial = TRIALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let message = MessageFile(self.git_dir().join(format!(
            "BONSAI_HOOK_TRIAL_MSG-{}-{trial}",
            std::process::id()
        )));
        std::fs::write(&message.0, "Try the hook\n").map_err(|source| crate::Error::Io {
            path: message.0.clone(),
            source,
        })?;
        let message_path = message.0.display().to_string();
        let mut args: Vec<String> = vec![
            "hook".into(),
            "run".into(),
            "--ignore-missing".into(),
            name.into(),
            "--".into(),
        ];
        match name {
            "commit-msg" | "prepare-commit-msg" => args.push(message_path),
            "pre-push" => {
                let remote = git
                    .run(&git.command(["remote"]).cwd(self.root()))
                    .ok()
                    .and_then(|o| o.stdout_lossy().lines().next().map(str::to_owned))
                    .unwrap_or_else(|| "origin".to_owned());
                let url = git
                    .run(
                        &git.command(["remote", "get-url", "--push", &remote])
                            .cwd(self.root()),
                    )
                    .map_or_else(|_| remote.clone(), |o| o.stdout_lossy().trim().to_owned());
                args.extend([remote, url]);
            }
            "post-checkout" => {
                let head = git
                    .run(&git.command(["rev-parse", "HEAD"]).cwd(self.root()))
                    .map_or_else(
                        |_| {
                            let sha256 = git
                                .run(
                                    &git.command(["rev-parse", "--show-object-format"])
                                        .cwd(self.root()),
                                )
                                .is_ok_and(|o| o.stdout_lossy().trim() == "sha256");
                            "0".repeat(if sha256 { 64 } else { 40 })
                        },
                        |o| o.stdout_lossy().trim().to_owned(),
                    );
                args.extend([head.clone(), head, "1".into()]);
            }
            "post-merge" => args.push("0".into()),
            _ => {}
        }
        let mut command = git
            .command(args)
            .cwd(self.root())
            .timeout(HOOK_TIMEOUT)
            .stop_gently(HOOK_GRACE);
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        let started = Instant::now();
        let output = git.run_unchecked(&command)?;
        let mut text = output.stdout_lossy();
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        if !errors.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&errors);
        }
        Ok(HookTrial {
            success: output.status.success(),
            code: output.status.code(),
            output: crate::plain_text(&text),
            took: started.elapsed(),
        })
    }
}
