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
    /// Classifies Git's own messages first: trace lines can hold an
    /// earlier attempt's failure (IPv6 tried before IPv4) that isn't why
    /// it gave up.
    fn classify(stderr: &str) -> Self {
        let own: String = stderr
            .lines()
            .filter(|line| !is_trace_line(line))
            .collect::<Vec<_>>()
            .join("\n");
        match Self::classify_text(&own) {
            // Once connected, earlier attempts' failures don't explain it.
            Self::Other
                if stderr.contains("debug1: Connection established")
                    || stderr.contains("Connected to ") =>
            {
                Self::Other
            }
            // Otherwise the last thing traced is the likeliest reason.
            Self::Other => {
                let traced: Vec<&str> = stderr.lines().filter(|line| is_trace_line(line)).collect();
                Self::classify_text(&traced[traced.len().saturating_sub(8)..].join("\n"))
            }
            problem => problem,
        }
    }

    fn classify_text(stderr: &str) -> Self {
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
            "connect tunnel failed",
            "returned error: 407",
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
        } else if has(&["timed out", "timeout was reached", "operation too slow"]) {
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

    /// What usually causes it and what to try, for this way of connecting.
    #[must_use]
    pub fn advice(self, transport: Transport) -> &'static str {
        let ssh = transport == Transport::Ssh;
        let local = transport == Transport::Local;
        match self {
            Self::Name => {
                "Check the address for typos. On a company network the server may only resolve on the VPN."
            }
            Self::Unreachable if ssh => {
                "A firewall or VPN may block SSH (port 22), or the server is down. Some hosts also take SSH on port 443, or over HTTPS."
            }
            Self::Unreachable => {
                "A firewall or VPN may block it, or the server is down. Git doesn't use the Mac's proxy settings: if you need a proxy, set http.proxy in Git Settings."
            }
            Self::TimedOut if ssh => {
                "The network is dropping SSH. Try another network or the VPN, or connect over HTTPS."
            }
            Self::TimedOut => {
                "The network or a proxy is dropping the connection. Try another network. Git doesn't use the Mac's proxy settings: if you need a proxy, set http.proxy in Git Settings."
            }
            Self::Certificate => {
                "Usually a company proxy or server uses its own certificate authority. Ask for its certificate file and set http.sslCAInfo to it in Git Settings. Don't turn off http.sslVerify."
            }
            Self::Proxy => {
                "Check the proxy's address (http.proxy, or HTTPS_PROXY), whether it's running, and a user name if it needs one."
            }
            Self::Authentication => RemoteFailure::Authentication.message(),
            Self::SshKey => RemoteFailure::SshKey.message(),
            Self::HostKey => RemoteFailure::HostKey.message(),
            Self::NotFound if local => {
                "There's no repository at that path. Check that the drive is connected and the folder still exists."
            }
            Self::NotFound => RemoteFailure::NotFound.message(),
            Self::Other => "Git's output below shows what it saw.",
        }
    }
}

/// A line of tracing (curl's or SSH's) rather than Git's own message.
fn is_trace_line(line: &str) -> bool {
    let line = line.trim_start();
    let debug = line
        .strip_prefix("debug")
        .and_then(|rest| rest.strip_prefix(|c: char| c.is_ascii_digit()))
        .is_some_and(|rest| rest.starts_with(':'));
    debug
        || line.starts_with("== Info")
        || line.starts_with("=> ")
        || line.starts_with("<= ")
        || line.get(..9).is_some_and(|stamp| {
            stamp.as_bytes()[2] == b':'
                && stamp.as_bytes()[5] == b':'
                && stamp.as_bytes()[8] == b'.'
        })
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

/// The host of an authority (`user@host:port`), IPv6 literals included.
fn host_of(authority: &str) -> Option<String> {
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    (!host.is_empty()).then(|| host.to_owned())
}

fn transport_of(url: &str) -> (Transport, Option<String>) {
    let lower = url.to_ascii_lowercase();
    let host_after = |rest: &str| host_of(rest.split('/').next().unwrap_or(rest));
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
    } else if let Some(rest) = lower.strip_prefix("git://") {
        (Transport::Other, host_after(rest))
    } else if lower.starts_with("file://") {
        (Transport::Local, None)
    } else if lower.contains("://")
        || lower.split_once("::").is_some_and(|(helper, _)| {
            !helper.is_empty()
                && helper
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.'))
        })
    {
        (Transport::Other, None)
    } else if let Some(colon) = scp_colon(&lower) {
        // scp-like: [user@]host:path
        (Transport::Ssh, host_of(&lower[..colon]))
    } else {
        // Anything else Git reads as a path.
        (Transport::Local, None)
    }
}

/// Where an scp-like address (`[user@]host:path`) splits host from path:
/// the first colon outside brackets, with no slash before it.
fn scp_colon(url: &str) -> Option<usize> {
    let mut in_brackets = false;
    for (at, c) in url.char_indices() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            '/' if !in_brackets => return None,
            ':' if !in_brackets => {
                // `C:\…` is a Windows drive, not a host.
                return (!(cfg!(windows) && at == 1)).then_some(at);
            }
            _ => {}
        }
    }
    None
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
    "curloptresolve",
    "proxysslcainfo",
    "sslkey",
    "emptyauth",
    "extraheader",
    "cookiefile",
];

/// Settings whose values can hold secrets.
const HIDDEN_SETTINGS: &[&str] = &["extraheader"];

/// The proxy variables curl reads for `transport`, one per pair (the
/// lowercase one wins), and `NO_PROXY` when a proxy applies.
fn proxy_variables(git: &crate::Git, transport: Transport) -> Vec<(String, String)> {
    let pairs: &[(&str, &str)] = match transport {
        // curl ignores an uppercase HTTP_PROXY.
        Transport::Http => &[("http_proxy", "http_proxy"), ("all_proxy", "ALL_PROXY")],
        _ => &[("https_proxy", "HTTPS_PROXY"), ("all_proxy", "ALL_PROXY")],
    };
    let mut found = Vec::new();
    for (lower, upper) in pairs {
        if let Some(value) = git.env_var(lower) {
            found.push(((*lower).to_owned(), value));
        } else if lower != upper
            && let Some(value) = git.env_var(upper)
        {
            found.push(((*upper).to_owned(), value));
        }
    }
    if !found.is_empty() {
        for name in ["no_proxy", "NO_PROXY"] {
            if let Some(value) = git.env_var(name) {
                found.push((name.to_owned(), value));
                break;
            }
        }
    }
    found
}

/// The host a proxy setting names.
fn proxy_host(proxy: &str) -> Option<String> {
    let rest = proxy.split_once("://").map_or(proxy, |(_, rest)| rest);
    host_of(rest.split('/').next().unwrap_or(rest)).map(|host| host.to_ascii_lowercase())
}

/// A proxy setting with its credentials hidden, `user:pass@host` included.
fn redact_proxy(value: &str) -> String {
    if value.contains("://") {
        return crate::redact::redact(value);
    }
    let authority = value.split('/').next().unwrap_or(value);
    match authority.rfind('@') {
        Some(at) => format!("***{}", &value[at..]),
        None => value.to_owned(),
    }
}

/// How Git talks to this SSH program: `plink` and `putty` take `-v` but not `-o`,
/// and the `simple` variant takes neither.
fn ssh_trace_args(command: &str, variant: Option<&str>) -> &'static str {
    let variant = variant.map(str::to_ascii_lowercase);
    let program = command
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(|c| c == '\'' || c == '"');
    let program = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);
    match variant.as_deref() {
        Some("simple") => "",
        Some("plink" | "putty" | "tortoiseplink") => " -v",
        Some("ssh") => " -v -o ConnectTimeout=20",
        _ if matches!(program, "plink" | "tortoiseplink" | "putty") => " -v",
        _ => " -v -o ConnectTimeout=20",
    }
}

fn is_false(value: &str) -> bool {
    ["false", "no", "off", "0"]
        .iter()
        .any(|word| value.trim().eq_ignore_ascii_case(word))
}

impl Repository {
    /// Reaches `remote` once (listing its branches) with tracing on, and
    /// reports what happened and the settings that apply.
    pub fn check_connection(
        &self,
        remote: &str,
        cancel: Option<crate::CancelToken>,
    ) -> Result<ConnectionReport> {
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
        // The first URL, as ls-remote uses.
        let configured = git
            .run_unchecked(
                &git.command(["config", "--get-all", &format!("remote.{remote}.url")])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let (transport, host) = transport_of(&url);

        let mut settings = Vec::new();
        let mut proxy = None;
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
                        if name == "proxy" {
                            proxy = Some(value.to_owned());
                        }
                        settings.push(ConnectionSetting {
                            risky: name == "sslverify" && is_false(value),
                            name: key.to_owned(),
                            value: if HIDDEN_SETTINGS.contains(&name) {
                                "(hidden)".to_owned()
                            } else if name == "proxy" {
                                redact_proxy(value)
                            } else {
                                crate::redact::redact(value)
                            },
                        });
                    }
                }
                for (name, value) in proxy_variables(git, transport) {
                    if proxy.is_none() && !name.eq_ignore_ascii_case("no_proxy") {
                        proxy = Some(value.clone());
                    }
                    settings.push(ConnectionSetting {
                        name,
                        value: redact_proxy(&value),
                        risky: false,
                    });
                }
                for name in ["GIT_SSL_NO_VERIFY", "GIT_SSL_CAINFO"] {
                    if let Some(value) = git.env_var(name) {
                        settings.push(ConnectionSetting {
                            risky: name == "GIT_SSL_NO_VERIFY",
                            name: name.to_owned(),
                            value,
                        });
                    }
                }
            }
            Transport::Ssh => {
                // Git's order: GIT_SSH_COMMAND, core.sshCommand, GIT_SSH.
                let configured_command = git
                    .run_unchecked(
                        &git.command(["config", "--get", "core.sshCommand"])
                            .cwd(self.root()),
                    )?
                    .stdout_lossy()
                    .trim()
                    .to_owned();
                let (name, command) = if let Some(value) = git.env_var("GIT_SSH_COMMAND") {
                    ("GIT_SSH_COMMAND", Some(value))
                } else if !configured_command.is_empty() {
                    ("core.sshcommand", Some(configured_command))
                } else if let Some(program) = git.env_var("GIT_SSH") {
                    // A program, not a command line: quote it for the shell.
                    (
                        "GIT_SSH",
                        Some(format!("'{}'", program.replace('\'', "'\\''"))),
                    )
                } else {
                    ("", None)
                };
                if let Some(command) = command {
                    settings.push(ConnectionSetting {
                        name: name.to_owned(),
                        value: command.clone(),
                        risky: false,
                    });
                    ssh_command = Some(command);
                }
            }
            Transport::Local | Transport::Other => {}
        }

        // Only curl's and SSH's tracing: GIT_TRACE would also show the
        // command lines of credential helpers, which can hold secrets.
        let mut command = git
            .command(["ls-remote", "--heads", "--", remote])
            .cwd(self.root())
            .env("LC_ALL", "C")
            .env("GIT_TRACE_REDACT", "1")
            .timeout(Duration::from_secs(30))
            .private();
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        match transport {
            Transport::Https | Transport::Http => {
                command = command
                    .env("GIT_TRACE_CURL", "1")
                    .env("GIT_TRACE_CURL_NO_DATA", "1");
            }
            Transport::Ssh => {
                // SSH says which keys it offered and why it gave up.
                let ssh = ssh_command.unwrap_or_else(|| "ssh".to_owned());
                let variant = git.env_var("GIT_SSH_VARIANT").or_else(|| {
                    git.run_unchecked(
                        &git.command(["config", "--get", "ssh.variant"])
                            .cwd(self.root()),
                    )
                    .ok()
                    .map(|output| output.stdout_lossy().trim().to_owned())
                    .filter(|value| !value.is_empty() && value != "auto")
                });
                let args = ssh_trace_args(&ssh, variant.as_deref());
                command = command.env("GIT_SSH_COMMAND", format!("{ssh}{args}"));
            }
            Transport::Local | Transport::Other => {}
        }
        // Kept as it arrives, so a timeout still shows how far it got.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = seen.clone();
        command = command.on_stderr(move |line| {
            if let Ok(mut seen) = sink.lock() {
                seen.push_str(line);
                seen.push('\n');
            }
        });
        let started = Instant::now();
        let output = git.run_unchecked(&command);
        let elapsed = started.elapsed();
        let so_far = || {
            seen.lock()
                .map_or_else(|_| String::new(), |seen| seen.clone())
        };
        let (outcome, log) = match output {
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                if output.status.success() {
                    (Ok(output.stdout_lossy().lines().count()), stderr)
                } else {
                    (Err(ConnectionProblem::classify(&stderr)), stderr)
                }
            }
            Err(Error::TimedOut(_)) => {
                let log = so_far();
                let status = |code: &str| {
                    log.lines().any(|line| {
                        line.split_once("Recv header: HTTP/")
                            .is_some_and(|(_, rest)| rest.split_whitespace().nth(1) == Some(code))
                    })
                };
                // Waiting on a prompt, not on the server.
                let problem = if status("401") {
                    ConnectionProblem::Authentication
                } else if status("407") {
                    ConnectionProblem::Proxy
                } else if log.contains("Are you sure you want to continue connecting")
                    || log.contains("authenticity of host")
                {
                    ConnectionProblem::HostKey
                } else if log.contains("Next authentication method")
                    || log.contains("read_passphrase")
                    || log.contains("Enter passphrase")
                {
                    ConnectionProblem::SshKey
                } else {
                    ConnectionProblem::TimedOut
                };
                (Err(problem), log)
            }
            Err(error) => return Err(error),
        };
        // Couldn't reach the proxy itself.
        let outcome = match (outcome, &proxy) {
            (
                Err(
                    problem @ (ConnectionProblem::Unreachable
                    | ConnectionProblem::TimedOut
                    | ConnectionProblem::Name),
                ),
                Some(proxy),
            ) if proxy_host(proxy).is_some_and(|host| {
                let log = log.to_ascii_lowercase();
                let names = |prefix: &str| {
                    log.match_indices(&format!("{prefix}{host}"))
                        .any(|(at, found)| {
                            log[at + found.len()..]
                                .chars()
                                .next()
                                .is_none_or(|next| matches!(next, ' ' | ':' | '\n' | '\'' | ','))
                        })
                };
                names("failed to connect to ")
                    || names("could not resolve host: ")
                    || names("could not resolve proxy: ")
                    // A proxy that never answers: no connection got made.
                    || (log.contains("trying ") && !log.contains("connected to ")
                        && problem == ConnectionProblem::TimedOut)
            }) =>
            {
                Err(ConnectionProblem::Proxy)
            }
            (outcome, _) => outcome,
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
            log: crate::redact::redact_trace(&log),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_proxy_credentials() {
        assert_eq!(redact_proxy("me:pw@proxy:8080"), "***@proxy:8080");
        assert_eq!(
            redact_proxy("http://me:pw@proxy:8080"),
            "http://***@proxy:8080"
        );
        assert_eq!(redact_proxy("proxy:8080"), "proxy:8080");
        assert_eq!(
            proxy_host("http://Proxy.Corp:8080").as_deref(),
            Some("proxy.corp")
        );
    }

    #[test]
    fn traces_ssh_programs_they_accept() {
        assert_eq!(
            ssh_trace_args("ssh -i key", None),
            " -v -o ConnectTimeout=20"
        );
        assert_eq!(ssh_trace_args("'C:\\PuTTY\\plink.exe'", None), " -v");
        assert_eq!(ssh_trace_args("/usr/bin/tortoiseplink -batch", None), " -v");
        assert_eq!(ssh_trace_args("myssh", Some("simple")), "");
        assert_eq!(ssh_trace_args("myssh", Some("putty")), " -v");
    }

    #[test]
    fn finds_trace_lines() {
        assert!(is_trace_line("debug3: send packet"));
        assert!(is_trace_line(
            "12:00:00.000000 http.c:756 => Send header: a"
        ));
        assert!(!is_trace_line(
            "fatal: Could not read from remote repository."
        ));
        assert!(!is_trace_line("débuté"));
    }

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
        assert_eq!(transport_of("~/repos/x"), (Transport::Local, None));
        assert_eq!(
            transport_of("git://host/x"),
            (Transport::Other, Some("host".into()))
        );
        assert_eq!(transport_of("ext::ssh x"), (Transport::Other, None));
        assert_eq!(
            transport_of("https://[::1]:8080/x"),
            (Transport::Https, Some("::1".into()))
        );
        assert_eq!(
            transport_of("git@[2001:db8::1]:repo"),
            (Transport::Ssh, Some("2001:db8::1".into()))
        );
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
    fn prefers_gits_own_message_to_earlier_attempts() {
        let stderr = "debug1: connect to address ::1 port 22: Connection timed out\ngit@x: Permission denied (publickey).";
        assert_eq!(
            ConnectionProblem::classify(stderr),
            ConnectionProblem::SshKey
        );
        let curl = "12:00:01.000000 http.c:700 == Info: connect to 10.0.0.1 port 443 failed: Connection timed out\nfatal: Authentication failed for 'https://x/'";
        assert_eq!(
            ConnectionProblem::classify(curl),
            ConnectionProblem::Authentication
        );
    }
}
