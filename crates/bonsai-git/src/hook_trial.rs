//! Hook Doctor: runs a hook on demand, the way Git would, to see whether
//! it works from Bonsai: a hook that finds its tools in Terminal can fail
//! here, where a Mac app starts with a shorter `PATH`.

use std::time::{Duration, Instant};

use crate::{CancelToken, Hook, Repository, Result};

/// Hooks that can be tried without a real commit, push or checkout, with
/// the arguments Git would pass made up.
pub const TRIABLE_HOOKS: [&str; 7] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-push",
    "post-checkout",
    "post-merge",
];

/// How long a tried hook may run before it's stopped.
const HOOK_TIMEOUT: Duration = Duration::from_secs(300);

/// What trying a hook did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookTrial {
    pub success: bool,
    /// Its exit code; `None` when it was stopped.
    pub code: Option<i32>,
    /// What it printed, both streams.
    pub output: String,
    pub took: Duration,
}

impl HookTrial {
    /// Whether it failed the way a missing program does: exit 127, or a
    /// shell's "command not found".
    #[must_use]
    pub fn missing_program(&self) -> bool {
        !self.success
            && (self.code == Some(127)
                || self.output.contains("command not found")
                || self.output.contains("No such file or directory"))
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
        Ok(crate::repo_settings::list_hooks(&self.hooks_dir()?))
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
                "Bonsai can't try the {name} hook on its own: it needs a real {}.",
                match name {
                    "pre-rebase" | "post-rewrite" => "rebase",
                    "pre-receive" | "update" | "post-receive" | "post-update" => "push to here",
                    _ => "Git operation",
                }
            )));
        }
        // Beside Git's own COMMIT_EDITMSG, gone when done.
        let message = MessageFile(self.git_dir().join("BONSAI_HOOK_TRIAL_MSG"));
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
                let git = self.git();
                let remote = git
                    .run(&git.command(["remote"]).cwd(self.root()))
                    .ok()
                    .and_then(|o| o.stdout_lossy().lines().next().map(str::to_owned))
                    .unwrap_or_else(|| "origin".to_owned());
                let url = git
                    .run(&git.command(["remote", "get-url", &remote]).cwd(self.root()))
                    .map_or_else(|_| remote.clone(), |o| o.stdout_lossy().trim().to_owned());
                args.extend([remote, url]);
            }
            "post-checkout" => {
                let git = self.git();
                let head = git
                    .run(&git.command(["rev-parse", "HEAD"]).cwd(self.root()))
                    .map_or_else(|_| "0".repeat(40), |o| o.stdout_lossy().trim().to_owned());
                args.extend([head.clone(), head, "1".into()]);
            }
            "post-merge" => args.push("0".into()),
            _ => {}
        }
        let git = self.git();
        let mut command = git.command(args).cwd(self.root()).timeout(HOOK_TIMEOUT);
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
