//! SSH keys on this Mac (CONTEXT.md: SSH key): the public keys in `~/.ssh`,
//! making a new one, and checking that a host accepts it.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

/// The file a new key is written to: the name SSH tries by default.
pub const DEFAULT_KEY: &str = "id_ed25519";

/// One public key in the SSH folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshKey {
    /// The file name without `.pub`, such as `id_ed25519`.
    pub name: String,
    /// The `.pub` file.
    pub path: PathBuf,
    /// The whole public key line, as a provider wants it.
    pub public: String,
    /// The algorithm in Git hosts' words: `ED25519`, `RSA`, `ECDSA`.
    pub kind: String,
    /// The comment at the end of the line, often an email address.
    pub comment: String,
    /// `SHA256:` and the key's hash, as `ssh-keygen -l` and providers show it.
    pub fingerprint: String,
}

impl SshKey {
    /// Reads a public key line: `type base64 [comment]`.
    #[must_use]
    pub fn parse(name: &str, path: PathBuf, line: &str) -> Option<Self> {
        let line = line.trim();
        let mut parts = line.splitn(3, char::is_whitespace);
        let algorithm = parts.next()?;
        let blob = parts.next()?;
        let comment = parts.next().unwrap_or("").trim().to_owned();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(blob)
            .ok()?;
        let kind = match algorithm {
            "ssh-ed25519" => "ED25519".to_owned(),
            "ssh-rsa" => "RSA".to_owned(),
            a if a.starts_with("ecdsa-") => "ECDSA".to_owned(),
            a if a.starts_with("sk-ssh-ed25519") => "ED25519-SK".to_owned(),
            a if a.starts_with("sk-ecdsa-") => "ECDSA-SK".to_owned(),
            "ssh-dss" => "DSA".to_owned(),
            _ => return None,
        };
        let hash = Sha256::digest(&bytes);
        Some(Self {
            name: name.to_owned(),
            path,
            public: line.to_owned(),
            kind,
            comment,
            fingerprint: format!(
                "SHA256:{}",
                base64::engine::general_purpose::STANDARD_NO_PAD.encode(hash)
            ),
        })
    }
}

/// `~/.ssh`.
#[must_use]
pub fn ssh_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh"))
}

/// The public keys in `dir`, by name. Files that aren't keys are skipped.
#[must_use]
pub fn list_keys(dir: &Path) -> Vec<SshKey> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut keys: Vec<SshKey> = read
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?.strip_suffix(".pub")?.to_owned();
            let text = std::fs::read_to_string(&path).ok()?;
            SshKey::parse(&name, path, text.lines().next()?)
        })
        .collect();
    keys.sort_by(|a, b| a.name.cmp(&b.name));
    keys
}

/// Makes an Ed25519 key at `dir/id_ed25519` with no passphrase, creating
/// the folder (readable only by you) if needed. Refuses to replace a key.
pub fn generate_key(dir: &Path, comment: &str) -> Result<SshKey, String> {
    let private = dir.join(DEFAULT_KEY);
    if private.exists() || private.with_extension("pub").exists() {
        return Err(format!("{} already exists.", private.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let output = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(&private)
        .output()
        .map_err(|e| format!("Couldn't run ssh-keygen: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let path = dir.join(format!("{DEFAULT_KEY}.pub"));
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    text.lines()
        .next()
        .and_then(|line| SshKey::parse(DEFAULT_KEY, path.clone(), line))
        .ok_or_else(|| "ssh-keygen wrote a key Bonsai can't read.".to_owned())
}

/// Why a host didn't accept a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionError {
    /// SSH has never seen this host: its keys, for the person to compare
    /// with the ones the host publishes before trusting it.
    UnknownHost(Vec<HostKey>),
    /// The host's key isn't the one SSH remembers.
    KeyChanged,
    Failed(String),
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownHost(keys) => match keys.first() {
                Some(key) => write!(
                    f,
                    "New host. Compare its {} fingerprint with the one the host publishes: {}",
                    key.kind, key.fingerprint
                ),
                None => f.write_str("SSH doesn't know this host yet."),
            },
            Self::KeyChanged => f.write_str(
                "This host's key changed since SSH last saw it, so someone may be in the way. Check with the host, then forget the old key with ssh-keygen -R and the host's name.",
            ),
            Self::Failed(text) => f.write_str(text),
        }
    }
}

/// A key a host offered, as `ssh-keyscan` prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKey {
    /// The whole `known_hosts` line.
    pub line: String,
    pub kind: String,
    pub fingerprint: String,
}

/// The keys in `ssh-keyscan` output, strongest first: Ed25519, then ECDSA,
/// then RSA. Comments and anything SSH wouldn't read are skipped.
#[must_use]
pub fn scanned_keys(text: &str) -> Vec<HostKey> {
    let mut keys: Vec<HostKey> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let (_, key) = line.split_once(char::is_whitespace)?;
            let parsed = SshKey::parse("", PathBuf::new(), key.trim())?;
            Some(HostKey {
                line: line.to_owned(),
                kind: parsed.kind,
                fingerprint: parsed.fingerprint,
            })
        })
        .collect();
    keys.sort_by_key(|key| match key.kind.as_str() {
        "ED25519" => 0,
        "ECDSA" => 1,
        _ => 2,
    });
    keys.dedup();
    keys
}

/// What `ssh -G` says about a host's keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeySettings {
    /// The first file SSH keeps trusted hosts in: `None` when it names
    /// none, `Err` when Bonsai can't tell where it is.
    pub known_hosts: Option<Result<PathBuf, ()>>,
    /// The name SSH looks the host up by: its `HostKeyAlias`, or the real
    /// host name, with the port when it isn't 22.
    pub lookup: Option<String>,
}

/// Reads `ssh -G` output. `home` is the home folder SSH expands `~` to.
/// Paths come unquoted and space-separated, so a path with a space can
/// only be read when it is the usual `~/.ssh/known_hosts`.
#[must_use]
pub fn host_key_settings(ssh_g: &str, home: Option<&Path>) -> HostKeySettings {
    let field = |name: &str| {
        ssh_g
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .map(str::trim)
    };
    let known_hosts = field("userknownhostsfile").and_then(|value| {
        let usual = home.map(|home| home.join(".ssh/known_hosts"));
        if let Some(usual) = usual.filter(|usual| {
            let usual = usual.to_string_lossy();
            value == usual || value.starts_with(&format!("{usual} "))
        }) {
            return Some(Ok(usual));
        }
        let first = value.split_whitespace().next()?;
        if first == "/dev/null" || first == "none" {
            return None;
        }
        let path = expand_home(first);
        // More than one word may be a path cut at a space: only trust the
        // first word when it names a file that's there.
        let unsure = if value.contains(char::is_whitespace) {
            !path.is_file()
        } else {
            !path.parent().is_some_and(Path::is_dir)
        };
        Some(if first.contains('%') || unsure {
            Err(())
        } else {
            Ok(path)
        })
    });
    let lookup = field("hostkeyalias")
        .filter(|alias| *alias != "none")
        .map(str::to_owned)
        .or_else(|| {
            let name = field("hostname")?;
            Some(match field("port") {
                Some(port) if port != "22" => format!("[{name}]:{port}"),
                _ => name.to_owned(),
            })
        });
    HostKeySettings {
        known_hosts,
        lookup,
    }
}

fn ssh_settings(host: &str) -> HostKeySettings {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    Command::new("ssh")
        .arg("-G")
        .arg(format!("git@{host}"))
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or(
            HostKeySettings {
                known_hosts: None,
                lookup: None,
            },
            |output| host_key_settings(&String::from_utf8_lossy(&output.stdout), home.as_deref()),
        )
}

/// The key parts (type and blob) `file` already holds for `name`, read with
/// `ssh-keygen -F`, which also finds hashed lines.
fn known_keys(file: &Path, name: &str) -> Vec<String> {
    Command::new("ssh-keygen")
        .arg("-F")
        .arg(name)
        .arg("-f")
        .arg(file)
        .output()
        .ok()
        .map_or_default(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| !line.starts_with('#'))
                .filter_map(|line| line.split_once(char::is_whitespace))
                .map(|(_, key)| key.trim().to_owned())
                .collect()
        })
}

/// The page where a well-known host lists its SSH keys' fingerprints.
#[must_use]
pub fn published_fingerprints(host: &str) -> Option<&'static str> {
    match host {
        "github.com" => Some(
            "https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/githubs-ssh-key-fingerprints",
        ),
        "gitlab.com" => Some("https://docs.gitlab.com/user/gitlab_com/#ssh-host-keys-fingerprints"),
        _ => None,
    }
}

/// Connects to `git@host` over SSH without running a command and reports
/// whether the host accepted a key. A host SSH doesn't know yet is never
/// trusted here: its keys come back for the person to check first.
pub fn test_connection(host: &str) -> Result<String, ConnectionError> {
    match probe(host) {
        Err(ConnectionError::UnknownHost(_)) => {
            let settings = ssh_settings(host);
            // Known by another kind of key: not new, and not to be trusted
            // again without a look.
            if let (Some(Ok(file)), Some(name)) = (&settings.known_hosts, &settings.lookup)
                && !known_keys(file, name).is_empty()
            {
                return Err(ConnectionError::Failed(
                    "SSH knows this host by another kind of key, and now it offers a different one. Someone may be in the way: check with the host before trusting it.".to_owned(),
                ));
            }
            Err(ConnectionError::UnknownHost(scan_host(host)?))
        }
        other => other,
    }
}

/// One strict connection attempt.
fn probe(host: &str) -> Result<String, ConnectionError> {
    let output = Command::new("ssh")
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=yes",
        ])
        .arg(format!("git@{host}"))
        .output()
        .map_err(|e| ConnectionError::Failed(format!("Couldn't run ssh: {e}")))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    connection_result(&text)
}

/// The key `host` offers, as SSH itself sees it: through the person's SSH
/// settings (host aliases, ports, proxies), written to a scratch file and
/// not trusted. Nothing is sent to sign in.
fn scan_host(host: &str) -> Result<Vec<HostKey>, ConnectionError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // A private folder of its own, made fresh: nothing else can put a
    // file or a link where ssh writes.
    let dir = std::env::temp_dir().join(format!("bonsai-host-key-{}-{nanos}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|e| ConnectionError::Failed(format!("Couldn't create {}: {e}", dir.display())))?;
    let file = dir.join("known_hosts");
    let quoted = file.to_string_lossy().replace('%', "%%");
    if quoted.contains('"') || quoted.contains("${") {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(ConnectionError::Failed(
            "The temporary folder's name has characters SSH can't take.".to_owned(),
        ));
    }
    let output = Command::new("ssh")
        .args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .arg("-o")
        .arg(format!("UserKnownHostsFile=\"{quoted}\""))
        .args([
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-o",
            "UpdateHostKeys=no",
        ])
        .args([
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "PasswordAuthentication=no",
        ])
        .args(["-o", "KbdInteractiveAuthentication=no"])
        .arg(format!("git@{host}"))
        .output();
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    let output = output.map_err(|e| ConnectionError::Failed(format!("Couldn't run ssh: {e}")))?;
    let keys = scanned_keys(&text);
    if keys.is_empty() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(ConnectionError::Failed(
            said.lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .map_or_else(
                    || "SSH doesn't know this host, and it sent no key.".to_owned(),
                    str::to_owned,
                ),
        ));
    }
    Ok(keys)
}

/// Adds `keys`, the ones the person was shown, to the file SSH keeps
/// trusted hosts in, then connects again.
pub fn trust_host(host: &str, keys: &[HostKey]) -> Result<String, ConnectionError> {
    let settings = ssh_settings(host);
    let file = match settings.known_hosts {
        Some(Ok(file)) => file,
        Some(Err(())) => {
            return Err(ConnectionError::Failed(
                "Bonsai can't tell which known_hosts file your SSH settings use. Connect once with ssh in Terminal instead.".to_owned(),
            ));
        }
        None => ssh_dir()
            .map(|dir| dir.join("known_hosts"))
            .ok_or_else(|| ConnectionError::Failed("Couldn't find the home folder.".to_owned()))?,
    };
    let known = settings
        .lookup
        .map_or_default(|name| known_keys(&file, &name));
    let fresh: Vec<HostKey> = keys
        .iter()
        .filter(|key| {
            let blob = key
                .line
                .split_once(char::is_whitespace)
                .map_or("", |(_, k)| k.trim());
            !known.iter().any(|k| k == blob)
        })
        .cloned()
        .collect();
    add_known_hosts(&file, &fresh).map_err(ConnectionError::Failed)?;
    match probe(host) {
        Err(ConnectionError::UnknownHost(_)) => Err(ConnectionError::Failed(format!(
            "Added the key to {}, but SSH still doesn't trust this host. Check UserKnownHostsFile in your SSH settings.",
            file.display()
        ))),
        other => other,
    }
}

/// Appends the keys' lines to a `known_hosts` file, making it (private)
/// when it isn't there yet. Lines already in it aren't added again.
pub fn add_known_hosts(file: &Path, keys: &[HostKey]) -> Result<(), String> {
    use std::io::Write as _;
    if let Some(dir) = file.parent()
        && !dir.exists()
    {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    let existing = std::fs::read_to_string(file).unwrap_or_default();
    let mut text = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        text.push('\n');
    }
    for key in keys {
        if !existing.lines().any(|line| line.trim() == key.line) {
            text.push_str(&key.line);
            text.push('\n');
        }
    }
    if text.trim().is_empty() {
        return Ok(());
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut out = options
        .open(file)
        .map_err(|e| format!("Couldn't open {}: {e}", file.display()))?;
    out.write_all(text.as_bytes())
        .map_err(|e| format!("Couldn't write {}: {e}", file.display()))
}

/// What a host's greeting says: `Ok` with the greeting when it accepted the
/// key, `Err` with why not. An unknown host comes back with no keys yet.
pub fn connection_result(text: &str) -> Result<String, ConnectionError> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("Warning: Permanently added"))
        .collect();
    let accepted = lines.iter().find(|line| {
        let lower = line.to_lowercase();
        lower.contains("successfully authenticated")
            || lower.starts_with("welcome to gitlab")
            || lower.starts_with("authenticated via")
            || lower.contains("you've successfully authenticated")
            || (lower.starts_with("hi ") && lower.contains('!'))
    });
    if let Some(line) = accepted {
        return Ok((*line).to_owned());
    }
    if lines
        .iter()
        .any(|line| line.contains("REMOTE HOST IDENTIFICATION HAS CHANGED"))
    {
        return Err(ConnectionError::KeyChanged);
    }
    if lines
        .iter()
        .any(|line| line.contains("REVOKED HOST KEY") || line.contains("revoked by file"))
    {
        return Err(ConnectionError::Failed(
            "Your SSH settings mark this host's key as revoked.".to_owned(),
        ));
    }
    if lines
        .iter()
        .any(|line| line.contains("host key is known for") || line.contains("authenticity of host"))
    {
        return Err(ConnectionError::UnknownHost(Vec::new()));
    }
    if lines
        .iter()
        .any(|line| line.contains("Host key verification failed"))
    {
        return Err(ConnectionError::Failed(
            "A host on the way, such as a jump host, isn't trusted yet. Connect once with ssh in Terminal to check it.".to_owned(),
        ));
    }
    if lines.iter().any(|line| line.contains("Permission denied")) {
        return Err(ConnectionError::Failed(
            "The host didn't accept any of your keys. Add one to your account.".to_owned(),
        ));
    }
    Err(ConnectionError::Failed(lines.last().map_or_else(
        || "No answer from the host.".to_owned(),
        |l| (*l).to_owned(),
    )))
}

/// `git config --global`, reading and writing `file` instead of the
/// usual global config when given.
fn git_config(file: Option<&Path>) -> Command {
    let mut command = Command::new("git");
    command.args(["config", "--global"]);
    if let Some(file) = file {
        command.env("GIT_CONFIG_GLOBAL", file);
    }
    command
}

/// The global Git setting for a key, or `None` when it isn't set.
fn global_config(file: Option<&Path>, name: &str) -> Option<String> {
    git_config(file)
        .args(["--get", name])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The key Git signs commits with everywhere: `user.signingkey` when
/// `gpg.format` is `ssh`. It may name the public or the private file.
/// `file` stands in for the global config in tests.
#[must_use]
pub fn signing_key(file: Option<&Path>) -> Option<PathBuf> {
    (global_config(file, "gpg.format").as_deref() == Some("ssh"))
        .then(|| global_config(file, "user.signingkey"))
        .flatten()
        .map(|key| match key.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME").map_or_else(
                || PathBuf::from(&key),
                |home| PathBuf::from(home).join(rest),
            ),
            None => PathBuf::from(key),
        })
}

/// Whether `key` is the one named by [`signing_key`].
#[must_use]
pub fn signs_with(key: &SshKey, signing: Option<&Path>) -> bool {
    signing.is_some_and(|path| path == key.path || path == key.path.with_extension(""))
}

/// Makes Git sign every commit and tag with `key`, in the global config:
/// `gpg.format=ssh`, `user.signingkey`, `commit.gpgsign` and `tag.gpgsign`.
/// Repository Settings can still turn it off for one repository. It also
/// trusts the key for your email (see [`trust_key`]), so History shows your
/// own signed commits as verified.
pub fn sign_with(key: &SshKey, file: Option<&Path>) -> Result<(), String> {
    let path = key.path.to_string_lossy().into_owned();
    for (name, value) in [
        ("gpg.format", "ssh"),
        ("user.signingkey", path.as_str()),
        ("commit.gpgsign", "true"),
        ("tag.gpgsign", "true"),
    ] {
        let output = git_config(file)
            .args([name, value])
            .output()
            .map_err(|e| format!("Couldn't run git: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
    }
    trust_key(key, file)
}

/// Adds `key` for the global `user.email` to Git's allowed signers file
/// (`gpg.ssh.allowedSignersFile`, set to `allowed_signers` beside the key
/// when it isn't set), which Git needs to check SSH signatures. Without an
/// email there is no one to trust it for, and nothing changes.
pub fn trust_key(key: &SshKey, file: Option<&Path>) -> Result<(), String> {
    let Some(email) = global_config(file, "user.email") else {
        return Ok(());
    };
    let signers = if let Some(path) = global_config(file, "gpg.ssh.allowedSignersFile") {
        expand_home(&path)
    } else {
        let path = key.path.with_file_name("allowed_signers");
        let output = git_config(file)
            .args(["gpg.ssh.allowedSignersFile", &path.to_string_lossy()])
            .output()
            .map_err(|e| format!("Couldn't run git: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        path
    };
    let existing = std::fs::read_to_string(&signers).unwrap_or_default();
    let updated = with_signer(&existing, &email, &key.public);
    if updated != existing {
        std::fs::write(&signers, updated)
            .map_err(|e| format!("Couldn't write {}: {e}", signers.display()))?;
    }
    Ok(())
}

/// `existing` allowed signers with a line trusting `public` for `email`,
/// unless one already does.
#[must_use]
pub fn with_signer(existing: &str, email: &str, public: &str) -> String {
    let key: Vec<&str> = public.split_whitespace().take(2).collect();
    let trusted = existing.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields
            .first()
            .is_some_and(|principals| principals.split(',').any(|p| p == email || p == "*"))
            && fields.windows(2).any(|pair| pair == key.as_slice())
    });
    if trusted {
        return existing.to_owned();
    }
    let mut text = existing.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    format!("{text}{email} namespaces=\"git\" {}\n", key.join(" "))
}

/// `~/x` with the home folder written out.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// What to call this Mac in a key's title: its name in Sharing settings,
/// else its host name.
#[must_use]
pub fn machine_name() -> String {
    let run = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|name| !name.is_empty())
    };
    run("scutil", &["--get", "ComputerName"])
        .or_else(|| run("hostname", &["-s"]))
        .unwrap_or_else(|| "this Mac".to_owned())
}

/// The comment for a new key: the global Git email, as GitHub's guide
/// suggests, or the Mac's name.
#[must_use]
pub fn key_comment() -> String {
    Command::new("git")
        .args(["config", "--global", "user.email"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|email| !email.is_empty())
        .unwrap_or_else(machine_name)
}

/// The page where a key is added by hand on each provider, for the host
/// [`crate::accounts::provider_host`] gives.
#[must_use]
pub fn keys_page(kind: bonsai_providers::ProviderKind, host: &str) -> String {
    use bonsai_providers::ProviderKind;
    match kind {
        ProviderKind::GitHub => format!("https://{host}/settings/ssh/new"),
        ProviderKind::GitLab => format!("https://{host}/-/user_settings/ssh_keys"),
        ProviderKind::Gitea => format!("https://{host}/user/settings/keys"),
        ProviderKind::Bitbucket => "https://bitbucket.org/account/settings/ssh-keys/".to_owned(),
        // `host` is `dev.azure.com/{organization}` here.
        ProviderKind::AzureDevOps => format!("https://{host}/_usersSettings/keys"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A made-up Ed25519 key (bytes 0 to 31).
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f ada@example.com";

    #[test]
    fn reads_a_public_key() {
        let key = SshKey::parse("id_ed25519", PathBuf::from("k.pub"), KEY).unwrap();
        assert_eq!(key.kind, "ED25519");
        assert_eq!(key.comment, "ada@example.com");
        assert_eq!(
            key.fingerprint,
            "SHA256:ZkAslGjFiUHdGf/WUL8rQvkib4PTvQatUV0OUQSncCA"
        );
        assert_eq!(key.public, KEY);
        assert_eq!(SshKey::parse("x", PathBuf::new(), "not a key"), None);
        assert_eq!(SshKey::parse("x", PathBuf::new(), "ssh-ed25519 !!!"), None);
    }

    #[test]
    fn reads_what_hosts_say() {
        assert_eq!(
            connection_result(
                "Hi ada! You've successfully authenticated, but GitHub does not provide shell access.\n"
            ),
            Ok("Hi ada! You've successfully authenticated, but GitHub does not provide shell access.".to_owned())
        );
        assert_eq!(
            connection_result("Welcome to GitLab, @ada!"),
            Ok("Welcome to GitLab, @ada!".to_owned())
        );
        assert!(
            connection_result("git@github.com: Permission denied (publickey).")
                .unwrap_err()
                .to_string()
                .contains("didn't accept")
        );
        assert!(connection_result("").is_err());
        assert_eq!(
            connection_result(
                "No ED25519 host key is known for github.com and you have requested strict checking.\nHost key verification failed.\n"
            ),
            Err(ConnectionError::UnknownHost(Vec::new()))
        );
        assert_eq!(
            connection_result(
                "@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.\n"
            ),
            Err(ConnectionError::KeyChanged)
        );
        assert_eq!(
            connection_result(
                "Host key ED25519 SHA256:x revoked by file /etc/ssh/revoked\nHost key verification failed.\n"
            ),
            Err(ConnectionError::Failed(
                "Your SSH settings mark this host's key as revoked.".to_owned()
            ))
        );
        // Without the reason, it isn't taken for a new host.
        assert!(!matches!(
            connection_result("Host key verification failed.\n"),
            Err(ConnectionError::UnknownHost(_))
        ));
    }

    #[test]
    fn reads_scanned_host_keys_strongest_first() {
        let ed25519 =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f";
        let text = format!(
            "# github.com:22 SSH-2.0-babeld\ngithub.com ssh-rsa AAAAB3NzaC1yc2E=\ngithub.com {ed25519}\n|1|c2FsdA==|aGFzaA== {ed25519}\nnonsense\n"
        );
        let keys = scanned_keys(&text);
        assert_eq!(
            keys.iter().map(|k| k.kind.as_str()).collect::<Vec<_>>(),
            ["ED25519", "ED25519", "RSA"]
        );
        assert_eq!(keys[0].line, format!("github.com {ed25519}"));
        assert_eq!(
            keys[0].fingerprint,
            "SHA256:ZkAslGjFiUHdGf/WUL8rQvkib4PTvQatUV0OUQSncCA"
        );
        assert!(
            ConnectionError::UnknownHost(keys)
                .to_string()
                .contains("ED25519 fingerprint with the one the host publishes: SHA256:ZkAsl")
        );
    }

    #[test]
    fn reads_where_ssh_keeps_trusted_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("Ada Lovelace");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let usual = home.join(".ssh/known_hosts");
        let read = |text: String| host_key_settings(&text, Some(&home));
        // A home folder with a space: the usual file is still found.
        let settings = read(format!(
            "user git\nhostname 127.0.0.1\nport 2222\nhostkeyalias none\nuserknownhostsfile {} {}2\n",
            usual.display(),
            usual.display()
        ));
        assert_eq!(settings.known_hosts, Some(Ok(usual.clone())));
        assert_eq!(settings.lookup.as_deref(), Some("[127.0.0.1]:2222"));
        let other = dir.path().join("kh");
        let settings = read(format!(
            "hostname github.com\nport 22\nhostkeyalias gh\nuserknownhostsfile {}\n",
            other.display()
        ));
        assert_eq!(settings.known_hosts, Some(Ok(other)));
        assert_eq!(settings.lookup.as_deref(), Some("gh"));
        assert_eq!(
            read("userknownhostsfile /dev/null\n".to_owned()).known_hosts,
            None
        );
        // Cut short at a space, or with tokens left: not guessed at.
        assert_eq!(
            read("userknownhostsfile /Users/Ada Lovelace/kh\n".to_owned()).known_hosts,
            Some(Err(()))
        );
        assert_eq!(
            read(format!("userknownhostsfile {}/%k\n", home.display())).known_hosts,
            Some(Err(()))
        );
    }

    #[test]
    fn adds_trusted_hosts_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ssh/known_hosts");
        let key = |line: &str| HostKey {
            line: line.to_owned(),
            kind: "ED25519".to_owned(),
            fingerprint: String::new(),
        };
        add_known_hosts(&file, &[key("a.example ssh-ed25519 AAAA")]).unwrap();
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap().trim_end()).unwrap();
        add_known_hosts(&file, &[key("b.example ssh-ed25519 BBBB")]).unwrap();
        add_known_hosts(&file, &[key("a.example ssh-ed25519 AAAA")]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "a.example ssh-ed25519 AAAA\nb.example ssh-ed25519 BBBB\n"
        );
    }

    #[test]
    fn sets_a_key_for_signing_in_the_global_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("gitconfig");
        std::fs::write(&config, "").unwrap();
        let file = Some(config.as_path());
        let key = SshKey::parse("id_ed25519", dir.path().join("id_ed25519.pub"), KEY).unwrap();
        assert_eq!(signing_key(file), None);
        sign_with(&key, file).unwrap();
        let signing = signing_key(file);
        assert!(signs_with(&key, signing.as_deref()));
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains("gpgsign = true"), "{text}");
        assert!(signs_with(&key, Some(&dir.path().join("id_ed25519"))));
        // No email yet, so no one to trust the key for.
        assert!(!dir.path().join("allowed_signers").exists());

        std::fs::write(&config, "[user]\n\temail = ada@example.com\n").unwrap();
        sign_with(&key, file).unwrap();
        sign_with(&key, file).unwrap();
        let signers = std::fs::read_to_string(dir.path().join("allowed_signers")).unwrap();
        let public: Vec<&str> = KEY.split_whitespace().take(2).collect();
        assert_eq!(
            signers,
            format!("ada@example.com namespaces=\"git\" {}\n", public.join(" "))
        );
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains("allowedSignersFile"), "{text}");
    }

    #[test]
    fn adds_a_signer_once() {
        let line = "ada@example.com namespaces=\"git\" ssh-ed25519 AAAA\n";
        assert_eq!(
            with_signer("", "ada@example.com", "ssh-ed25519 AAAA ada"),
            line
        );
        assert_eq!(
            with_signer(line, "ada@example.com", "ssh-ed25519 AAAA x"),
            line
        );
        assert_eq!(
            with_signer(
                "bob@example.com ssh-ed25519 AAAA",
                "ada@example.com",
                "ssh-ed25519 AAAA"
            ),
            format!("bob@example.com ssh-ed25519 AAAA\n{line}")
        );
    }

    #[test]
    fn makes_lists_and_never_replaces_a_key() {
        if Command::new("ssh-keygen").arg("-?").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Host *\n").unwrap();
        std::fs::write(ssh.join("old.pub"), format!("{KEY}\n")).unwrap();
        let made = generate_key(&ssh, "ada@example.com").unwrap();
        assert_eq!(made.name, DEFAULT_KEY);
        assert_eq!(made.kind, "ED25519");
        assert!(ssh.join(DEFAULT_KEY).exists());
        let keys = list_keys(&ssh);
        let names: Vec<&str> = keys.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, [DEFAULT_KEY, "old"]);
        assert!(generate_key(&ssh, "again").is_err());
        // ssh-keygen agrees on the fingerprint.
        let listed = Command::new("ssh-keygen")
            .arg("-lf")
            .arg(ssh.join("old.pub"))
            .output()
            .unwrap();
        let old = keys.iter().find(|k| k.name == "old").unwrap();
        assert!(String::from_utf8_lossy(&listed.stdout).contains(&old.fingerprint));
    }
}
