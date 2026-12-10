//! Check Connection: reaches a remote once, with Git's tracing on, and says
//! in plain words what stands in the way: the name, the network, a proxy,
//! the server's certificate, or the sign-in.

use std::time::{Duration, Instant};

use crate::{Error, RemoteFailure, Repository, Result};

/// How Git talks to a remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Https,
    Http,
    Ssh,
    /// A folder or file on this computer (or a mounted drive).
    Local,
    Other,
}

/// What kept Git from reaching a remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionProblem {
    /// The host name doesn't resolve.
    Name,
    /// Nothing answered, or the connection was refused.
    Unreachable,
    TimedOut,
    /// The server's certificate isn't trusted.
    Certificate,
    /// The proxy refused or needs a sign-in.
    Proxy,
    Authentication,
    SshKey,
    HostKey,
    NotFound,
    Other,
}

impl ConnectionProblem {
    fn classify(stderr: &str) -> Self {
        let text = stderr.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
        if has(&[
            "could not resolve host",
            "could not resolve hostname",
            "name or service not known",
            "nodename nor servname",
            "temporary failure in name resolution",
        ]) {
            if has(&["could not resolve proxy"]) {
                Self::Proxy
            } else {
                Self::Name
            }
        } else if has(&[
            "received http code 407",
            "proxy connect aborted",
            "could not resolve proxy",
            "proxy authentication required",
            "unable to receive initial socks5",
        ]) {
            Self::Proxy
        } else if has(&[
            "ssl certificate problem",
            "server certificate verification failed",
            "unable to get local issuer certificate",
            "self signed certificate",
            "self-signed certificate",
            "certificate has expired",
            "certificate verify failed",
            "ssl: no alternative certificate subject name",
            "schannel: next initializesecuritycontext failed",
        ]) {
            Self::Certificate
        } else if has(&["timed out", "operation timed out"]) {
            Self::TimedOut
        } else {
            match RemoteFailure::classify(stderr) {
                Some(RemoteFailure::Authentication) => Self::Authentication,
                Some(RemoteFailure::SshKey) => Self::SshKey,
                Some(RemoteFailure::HostKey) => Self::HostKey,
                Some(RemoteFailure::NotFound) => Self::NotFound,
                Some(RemoteFailure::Network) => Self::Unreachable,
                None => Self::Other,
            }
        }
    }

    /// A one-line summary.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Name => "The server's name doesn't resolve",
            Self::Unreachable => "The server can't be reached",
            Self::TimedOut => "The server didn't answer in time",
            Self::Certificate => "The server's certificate isn't trusted",
            Self::Proxy => "The proxy is in the way",
            Self::Authentication => "The server didn't accept your sign-in",
            Self::SshKey => "The server didn't accept your SSH key",
            Self::HostKey => "SSH doesn't know this server yet",
            Self::NotFound => "The repository isn't there",
            Self::Other => "Git couldn't reach the remote",
        }
    }

    /// What usually causes it and what to try.
    #[must_use]
    pub fn advice(self) -> &'static str {
        match self {
            Self::Name => {
                "Check the address for typos. On a company network the server may only resolve on the VPN."
            }
            Self::Unreachable => {
                "A firewall or VPN may block it, or the server is down. If you're behind a proxy, set http.proxy in Git Settings."
            }
            Self::TimedOut => {
                "The network or a proxy is dropping the connection. Try another network, or set http.proxy in Git Settings if you need a proxy."
            }
            Self::Certificate => {
                "Usually a company proxy or server uses its own certificate authority. Ask for its certificate file and set http.sslCAInfo to it in Git Settings. Don't turn off http.sslVerify."
            }
            Self::Proxy => {
                "Check http.proxy (or HTTPS_PROXY): its address, and a user name if the proxy needs one."
            }
            Self::Authentication => RemoteFailure::Authentication.message(),
            Self::SshKey => RemoteFailure::SshKey.message(),
            Self::HostKey => RemoteFailure::HostKey.message(),
            Self::NotFound => RemoteFailure::NotFound.message(),
            Self::Other => "The details below show what Git saw.",
        }
    }
}

/// A setting or environment variable that changes how Git connects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionSetting {
    pub name: String,
    pub value: String,
    /// Worth a warning, such as certificate checks turned off.
    pub risky: bool,
}

/// What Check Connection found.
#[derive(Clone, Debug)]
pub struct ConnectionReport {
    pub remote: String,
    /// The address Git uses, after `insteadOf` rewrites, credentials hidden.
    pub url: String,
    /// The address as configured, when a rewrite changed it.
    pub configured: Option<String>,
    pub transport: Transport,
    pub host: Option<String>,
    pub settings: Vec<ConnectionSetting>,
    /// `Ok(branch count)` when the remote answered.
    pub outcome: std::result::Result<usize, ConnectionProblem>,
    pub elapsed: Duration,
    /// Git's traced output, credentials and headers hidden.
    pub log: String,
}

fn transport_of(url: &str) -> (Transport, Option<String>) {
    let lower = url.to_ascii_lowercase();
    let host_after = |rest: &str| {
        let authority = rest.split('/').next().unwrap_or(rest);
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = host.split(':').next().unwrap_or(host);
        (!host.is_empty()).then(|| host.to_owned())
    };
    if let Some(rest) = lower.strip_prefix("https://") {
        (Transport::Https, host_after(rest))
    } else if let Some(rest) = lower.strip_prefix("http://") {
        (Transport::Http, host_after(rest))
    } else if let Some(rest) = lower
        .strip_prefix("ssh://")
        .or_else(|| lower.strip_prefix("git+ssh://"))
        .or_else(|| lower.strip_prefix("ssh+git://"))
    {
        (Transport::Ssh, host_after(rest))
    } else if lower.starts_with("file://") || lower.starts_with('/') || lower.starts_with('.') {
        (Transport::Local, None)
    } else if let Some((before, _)) = lower.split_once(':')
        && !before.contains('/')
        && before.len() > 1
    {
        // scp-like: [user@]host:path
        (
            Transport::Ssh,
            Some(before.rsplit('@').next().unwrap_or(before).to_owned()),
        )
    } else {
        (Transport::Other, None)
    }
}

/// Hides credentials, and drops header lines that carry them.
fn clean_log(text: &str) -> String {
    text.lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            ![
                "authorization:",
                "cookie:",
                "set-cookie:",
                "proxy-authorization:",
            ]
            .iter()
            .any(|header| lower.contains(header))
        })
        .map(crate::redact::redact)
        .collect::<Vec<_>>()
        .join("\n")
}

const HTTP_SETTINGS: &[&str] = &[
    "proxy",
    "proxyauthmethod",
    "sslverify",
    "sslcainfo",
    "sslcapath",
    "sslbackend",
    "sslcert",
    "sslversion",
    "version",
    "lowspeedlimit",
    "lowspeedtime",
    "postbuffer",
    "followredirects",
];

impl Repository {
    /// Reaches `remote` once (listing its branches) with tracing on, and
    /// reports what happened and the settings that apply.
    pub fn check_connection(&self, remote: &str) -> Result<ConnectionReport> {
        let git = self.git();
        let url = git
            .run(
                &git.command(["ls-remote", "--get-url", "--", remote])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        if url.is_empty() {
            return Err(Error::Refused(format!("{remote} has no address.")));
        }
        let configured = git
            .run_unchecked(
                &git.command(["config", "--get", &format!("remote.{remote}.url")])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        let (transport, host) = transport_of(&url);

        let mut settings = Vec::new();
        let mut ssh_command = None;
        match transport {
            Transport::Https | Transport::Http => {
                let output = git.run_unchecked(
                    &git.command(["config", "--get-urlmatch", "http", &url])
                        .cwd(self.root())
                        .private(),
                )?;
                for line in output.stdout_lossy().lines() {
                    let (key, value) = line.split_once(' ').unwrap_or((line, "true"));
                    let name = key.strip_prefix("http.").unwrap_or(key);
                    if HTTP_SETTINGS.contains(&name) {
                        settings.push(ConnectionSetting {
                            risky: name == "sslverify"
                                && matches!(value, "false" | "no" | "off" | "0"),
                            name: key.to_owned(),
                            value: crate::redact::redact(value),
                        });
                    }
                }
                for variable in [
                    "HTTPS_PROXY",
                    "https_proxy",
                    "HTTP_PROXY",
                    "http_proxy",
                    "ALL_PROXY",
                    "all_proxy",
                    "NO_PROXY",
                    "no_proxy",
                    "GIT_SSL_NO_VERIFY",
                    "GIT_SSL_CAINFO",
                ] {
                    if let Some(value) = git.env_var(variable) {
                        settings.push(ConnectionSetting {
                            risky: variable == "GIT_SSL_NO_VERIFY",
                            name: variable.to_owned(),
                            value: crate::redact::redact(&value),
                        });
                    }
                }
            }
            Transport::Ssh => {
                if let Some(value) = git.env_var("GIT_SSH_COMMAND") {
                    settings.push(ConnectionSetting {
                        name: "GIT_SSH_COMMAND".into(),
                        value: value.clone(),
                        risky: false,
                    });
                    ssh_command = Some(value);
                } else {
                    let value = git
                        .run_unchecked(
                            &git.command(["config", "--get", "core.sshCommand"])
                                .cwd(self.root()),
                        )?
                        .stdout_lossy()
                        .trim()
                        .to_owned();
                    if !value.is_empty() {
                        settings.push(ConnectionSetting {
                            name: "core.sshcommand".into(),
                            value: value.clone(),
                            risky: false,
                        });
                        ssh_command = Some(value);
                    }
                }
            }
            Transport::Local | Transport::Other => {}
        }

        let mut command = git
            .command(["ls-remote", "--heads", "--", remote])
            .cwd(self.root())
            .env("LC_ALL", "C")
            .env("GIT_TRACE", "1")
            .env("GIT_TRACE_REDACT", "1")
            .timeout(Duration::from_secs(30))
            .private();
        match transport {
            Transport::Https | Transport::Http => {
                command = command
                    .env("GIT_TRACE_CURL", "1")
                    .env("GIT_TRACE_CURL_NO_DATA", "1");
            }
            Transport::Ssh => {
                // SSH says which keys it offered and why it gave up.
                let ssh = ssh_command.unwrap_or_else(|| "ssh".to_owned());
                command = command.env("GIT_SSH_COMMAND", format!("{ssh} -v"));
            }
            Transport::Local | Transport::Other => {}
        }
        let started = Instant::now();
        let output = git.run_unchecked(&command);
        let elapsed = started.elapsed();
        let (outcome, log) = match output {
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                if output.status.success() {
                    (Ok(output.stdout_lossy().lines().count()), stderr)
                } else {
                    (Err(ConnectionProblem::classify(&stderr)), stderr)
                }
            }
            Err(Error::TimedOut(_)) => (Err(ConnectionProblem::TimedOut), String::new()),
            Err(error) => return Err(error),
        };
        Ok(ConnectionReport {
            remote: remote.to_owned(),
            url: crate::redact::redact(&url),
            configured: (!configured.is_empty() && configured != url)
                .then(|| crate::redact::redact(&configured)),
            transport,
            host,
            settings,
            outcome,
            elapsed,
            log: clean_log(&log),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_transports_apart() {
        assert_eq!(
            transport_of("https://me@github.com:443/a/b.git"),
            (Transport::Https, Some("github.com".into()))
        );
        assert_eq!(
            transport_of("git@gitlab.com:a/b.git"),
            (Transport::Ssh, Some("gitlab.com".into()))
        );
        assert_eq!(
            transport_of("ssh://git@host:2222/x"),
            (Transport::Ssh, Some("host".into()))
        );
        assert_eq!(transport_of("/srv/repos/x.git"), (Transport::Local, None));
        assert_eq!(transport_of("C:/repos/x"), (Transport::Other, None));
    }

    #[test]
    fn classifies_connection_problems() {
        let cases = [
            (
                "fatal: unable to access 'https://x/': Could not resolve host: x",
                ConnectionProblem::Name,
            ),
            (
                "fatal: unable to access 'https://x/': Could not resolve proxy: p",
                ConnectionProblem::Proxy,
            ),
            (
                "fatal: unable to access 'https://x/': Received HTTP code 407 from proxy after CONNECT",
                ConnectionProblem::Proxy,
            ),
            (
                "fatal: unable to access 'https://x/': SSL certificate problem: unable to get local issuer certificate",
                ConnectionProblem::Certificate,
            ),
            (
                "fatal: unable to access 'https://x/': Failed to connect to x port 443 after 5 ms: Couldn't connect to server",
                ConnectionProblem::Unreachable,
            ),
            (
                "ssh: connect to host x port 22: Operation timed out",
                ConnectionProblem::TimedOut,
            ),
            (
                "git@x: Permission denied (publickey).",
                ConnectionProblem::SshKey,
            ),
            (
                "fatal: Authentication failed for 'https://x/'",
                ConnectionProblem::Authentication,
            ),
            ("something else", ConnectionProblem::Other),
        ];
        for (stderr, problem) in cases {
            assert_eq!(ConnectionProblem::classify(stderr), problem, "{stderr}");
        }
    }

    #[test]
    fn drops_credential_headers() {
        let log =
            "=> Send header: Authorization: Basic abc\n=> Send header: Host: x\nhttps://me:tok@x/y";
        assert_eq!(clean_log(log), "=> Send header: Host: x\nhttps://***@x/y");
    }
}
