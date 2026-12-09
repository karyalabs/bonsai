//! Finds a sign-in the Mac already has for a host, so connecting an account
//! can be one click: the GitHub CLI's token, the GitLab CLI's token, or the
//! token Git's own credential helper saved the last time you pushed over
//! HTTPS. Nothing here prompts: Git runs with prompts turned off, so a host
//! with nothing saved simply finds nothing.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use bonsai_keychain::Secret;
use bonsai_providers::ProviderKind;

/// Where a found sign-in came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    GitHubCli,
    GitLabCli,
    Git,
}

impl Source {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::GitHubCli => "the GitHub CLI (gh)",
            Self::GitLabCli => "the GitLab CLI (glab)",
            Self::Git => "Git's saved credentials",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Found {
    pub source: Source,
    pub token: Secret,
}

/// Looks for a sign-in for a provider on a host. Runs programs, so call it
/// off the main thread.
pub type Finder = Arc<dyn Fn(ProviderKind, &str) -> Option<Found> + Send + Sync>;

/// The finder that asks `gh`, `glab` and `git credential fill`.
#[must_use]
pub fn system_finder() -> Finder {
    Arc::new(find)
}

/// A finder that never finds anything.
#[must_use]
pub fn no_finder() -> Finder {
    Arc::new(|_, _| None)
}

const TIMEOUT: Duration = Duration::from_secs(5);

fn find(kind: ProviderKind, host: &str) -> Option<Found> {
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    let cli = match kind {
        ProviderKind::GitHub => run("gh", &["auth", "token", "--hostname", host], None)
            .and_then(|out| token_line(&out))
            .map(|token| (Source::GitHubCli, token)),
        ProviderKind::GitLab => run("glab", &["config", "get", "token", "--host", host], None)
            .and_then(|out| token_line(&out))
            .map(|token| (Source::GitLabCli, token)),
        // Bitbucket signs in with an Atlassian email and API token, which
        // Git's saved app passwords don't match. Git's saved credentials
        // for Gitea are often the account password, which its API doesn't
        // take as a token.
        // Git Credential Manager keeps Azure DevOps sign-ins as Entra
        // tokens, not the personal access tokens Bonsai's API calls take.
        ProviderKind::Bitbucket | ProviderKind::Gitea | ProviderKind::AzureDevOps => return None,
    };
    let (source, token) = cli.or_else(|| {
        let input = format!("protocol=https\nhost={host}\n\n");
        run(
            "git",
            &["-c", "credential.interactive=never", "credential", "fill"],
            Some(&input),
        )
        .and_then(|out| credential_password(&out))
        .map(|token| (Source::Git, token))
    })?;
    Some(Found {
        source,
        token: Secret::new(token),
    })
}

/// The first line of a CLI's output, when it looks like a token.
fn token_line(output: &str) -> Option<String> {
    let line = output.lines().next()?.trim();
    (line.len() >= 8 && !line.contains(char::is_whitespace)).then(|| line.to_owned())
}

/// The `password=` value of `git credential fill`'s answer.
fn credential_password(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.strip_prefix("password="))
        .map(str::trim)
        .filter(|password| !password.is_empty() && !password.contains(char::is_whitespace))
        .map(str::to_owned)
}

/// Apps started from the Dock don't get the shell's `PATH`, so also look
/// where Homebrew and installers put command-line tools.
fn locate(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(
            ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
                .into_iter()
                .map(PathBuf::from),
        )
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Runs a program with prompts off and a time limit, returning its output
/// when it succeeds.
fn run(program: &str, args: &[&str], input: Option<&str>) -> Option<String> {
    let program = locate(program)?;
    let mut child = Command::new(program)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(input.as_bytes());
    }
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tokens_from_cli_output() {
        assert_eq!(
            token_line("gho_abcdefghijkl\n").as_deref(),
            Some("gho_abcdefghijkl")
        );
        assert_eq!(token_line(""), None);
        assert_eq!(token_line("no oauth token found\n"), None);
    }

    #[test]
    fn reads_the_password_from_git_credential() {
        let out = "protocol=https\nhost=github.com\nusername=ada\npassword=ghp_secret123\n";
        assert_eq!(credential_password(out).as_deref(), Some("ghp_secret123"));
        assert_eq!(credential_password("protocol=https\nhost=x\n"), None);
    }

    #[test]
    fn finds_nothing_for_bitbucket_or_bad_hosts() {
        assert!(find(ProviderKind::Bitbucket, "bitbucket.org").is_none());
        assert!(find(ProviderKind::GitHub, "").is_none());
        assert!(find(ProviderKind::GitHub, "a b").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn git_credential_answers_from_a_helper_without_prompting() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("gitconfig");
        let helper = dir.path().join("helper.sh");
        std::fs::write(
            &helper,
            "#!/bin/sh\n[ \"$1\" = get ] && printf 'username=ada\\npassword=tok_from_helper\\n'\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            &config,
            format!("[credential]\n\thelper = {}\n", helper.display()),
        )
        .unwrap();
        // Run git directly with this config: the helper answers.
        let out = Command::new("git")
            .args(["-c", "credential.interactive=never", "credential", "fill"])
            .env("GIT_CONFIG_GLOBAL", &config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(b"protocol=https\nhost=example.test\n\n")?;
                child.wait_with_output()
            })
            .unwrap();
        let out = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            credential_password(&out).as_deref(),
            Some("tok_from_helper")
        );
    }
}
