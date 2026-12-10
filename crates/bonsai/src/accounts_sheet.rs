//! The Accounts sheet: connected accounts with their status, signing in
//! with a token (or GitHub's device flow when Bonsai has a client ID), and
//! signing out.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use bonsai_keychain::{Secret, TokenKey};
use bonsai_providers::{
    DeviceCode, DevicePoll, Error, Expiry, GitHub, HttpClient, KeyUse, ProviderKind, TokenInfo,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, IntoElement, ParentElement as _,
    Render, SharedString, Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{
        Accounts, Connected, SignInMethod, account_provider, default_host, provider, provider_host,
    },
    existing_sign_in::{Finder, Found},
    ssh_keys::{self, SshKey},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

#[cfg(not(test))]
fn default_finder() -> Finder {
    crate::existing_sign_in::system_finder()
}

#[cfg(test)]
fn default_finder() -> Finder {
    crate::existing_sign_in::no_finder()
}

/// What the Azure DevOps host field means, as [`crate::accounts::provider`]
/// takes it: `dev.azure.com/{organization}` however it was typed, or a
/// server's collection URL without `https://`, such as
/// `tfs.example.com/tfs/DefaultCollection`. It ends in `/` until it names
/// an organization or collection.
fn azure_host(typed: &str) -> String {
    use bonsai_providers::azure::{HOST, Instance};
    match Instance::parse(typed) {
        Some(instance) if instance.is_server() => instance.api_url().map_or_else(
            || format!("{}/", instance.base.trim_start_matches("https://")),
            |url| url.trim_start_matches("https://").to_owned(),
        ),
        Some(instance) => format!("{HOST}/{}", instance.organization.unwrap_or_default()),
        None => format!("{HOST}/"),
    }
}

/// Bonsai's GitHub OAuth app, set at build time. Without it, GitHub signs
/// in with a personal access token only.
pub const GITHUB_CLIENT_ID: Option<&str> = option_env!("BONSAI_GITHUB_CLIENT_ID");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Checking,
    Connected,
    /// The token was revoked or expired: sign in again.
    Expired,
    /// The token is gone from the Keychain.
    Missing,
    Unreachable(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    List,
    Add,
    Device(DeviceCode),
    Working(SharedString),
    /// The SSH keys on this Mac.
    Keys,
}

/// How loud a line about a token is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Warning,
    Error,
}

/// Where adding one key to one account got to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyUpload {
    Adding,
    Added(KeyUse),
    Failed(SharedString),
}

pub enum AccountsEvent {
    Dismissed,
}

pub struct AccountsSheet {
    accounts: Accounts,
    client: Arc<dyn HttpClient>,
    statuses: HashMap<TokenKey, Status>,
    /// What each account's host says about its token.
    health: HashMap<TokenKey, TokenInfo>,
    /// Seconds since the epoch, for how long tokens have left; a fixed
    /// time in tests and screenshots.
    now: Option<u64>,
    phase: Phase,
    kind: ProviderKind,
    host: Entity<InputState>,
    email: Entity<InputState>,
    /// The pasted token, never shown.
    token: Option<Secret>,
    error: Option<SharedString>,
    /// Looks for a sign-in this Mac already has (gh, glab, Git's helper).
    finder: Finder,
    /// What the finder found for `kind` on the host typed in.
    found: Option<Found>,
    lookup: Option<Task<()>>,
    /// `~/.ssh`, or another folder in tests.
    ssh_dir: Option<PathBuf>,
    keys: Vec<SshKey>,
    /// The key Git signs commits with, from the global config.
    signing: Option<PathBuf>,
    /// Stands in for the global Git config in tests.
    git_config: Option<PathBuf>,
    generating: bool,
    /// By key fingerprint and account.
    uploads: HashMap<(String, TokenKey), KeyUpload>,
    /// By host: `None` while checking.
    connections: HashMap<String, Option<Result<SharedString, ssh_keys::ConnectionError>>>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AccountsEvent> for AccountsSheet {}

impl AccountsSheet {
    pub fn new(
        accounts: Accounts,
        client: Arc<dyn HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("github.com"));
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("Atlassian account email"));
        let mut subscriptions: Vec<Subscription> = [&host, &email]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        subscriptions.push(cx.subscribe(&host, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && this.phase == Phase::Add {
                this.look_up(cx);
            }
        }));
        let mut this = Self {
            accounts,
            client,
            statuses: HashMap::new(),
            health: HashMap::new(),
            now: None,
            phase: Phase::List,
            kind: ProviderKind::GitHub,
            host,
            email,
            token: None,
            error: None,
            finder: default_finder(),
            found: None,
            lookup: None,
            ssh_dir: ssh_keys::ssh_dir(),
            keys: Vec::new(),
            signing: None,
            git_config: None,
            generating: false,
            uploads: HashMap::new(),
            connections: HashMap::new(),
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.load_keys();
        this.check_all(cx);
        this
    }

    /// Reads the keys from another folder than `~/.ssh`.
    pub fn set_ssh_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.ssh_dir = Some(dir);
        self.load_keys();
        cx.notify();
    }

    /// Reads and writes this file instead of the global Git config.
    pub fn set_git_config(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        self.git_config = Some(file);
        self.load_keys();
        cx.notify();
    }

    fn load_keys(&mut self) {
        self.keys = self.ssh_dir.as_deref().map_or_default(ssh_keys::list_keys);
        self.signing = ssh_keys::signing_key(self.git_config.as_deref());
    }

    /// Whether Git signs commits with `key`.
    #[must_use]
    pub fn signs_with(&self, key: &SshKey) -> bool {
        ssh_keys::signs_with(key, self.signing.as_deref())
    }

    /// Makes Git sign every commit and tag with `key`.
    pub fn sign_with(&mut self, key: &SshKey, cx: &mut Context<Self>) {
        match ssh_keys::sign_with(key, self.git_config.as_deref()) {
            Ok(()) => self.error = None,
            Err(error) => self.error = Some(error.into()),
        }
        self.load_keys();
        cx.notify();
    }

    #[must_use]
    pub fn keys(&self) -> &[SshKey] {
        &self.keys
    }

    #[must_use]
    pub fn upload(&self, fingerprint: &str, account: &TokenKey) -> Option<&KeyUpload> {
        self.uploads.get(&(fingerprint.to_owned(), account.clone()))
    }

    pub fn show_keys(&mut self, cx: &mut Context<Self>) {
        self.load_keys();
        self.error = None;
        self.phase = Phase::Keys;
        cx.notify();
    }

    /// Whether a new key can be made: SSH's default key file is free.
    #[must_use]
    pub fn can_generate_key(&self) -> bool {
        self.ssh_dir.as_ref().is_some_and(|dir| {
            !dir.join(ssh_keys::DEFAULT_KEY).exists()
                && !self.keys.iter().any(|k| k.name == ssh_keys::DEFAULT_KEY)
        })
    }

    /// Makes `~/.ssh/id_ed25519`.
    pub fn generate_key(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.ssh_dir.clone() else {
            return;
        };
        if self.generating {
            return;
        }
        self.generating = true;
        self.error = None;
        cx.notify();
        let task =
            cx.background_spawn(
                async move { ssh_keys::generate_key(&dir, &ssh_keys::key_comment()) },
            );
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.generating = false;
                if let Err(error) = result {
                    this.error = Some(error.into());
                }
                this.load_keys();
                cx.notify();
            });
        }));
    }

    /// Adds a key to an account on its provider.
    pub fn add_key(&mut self, key: &SshKey, connected: &Connected, cx: &mut Context<Self>) {
        let id = (key.fingerprint.clone(), connected.key());
        let Some(token) = self.accounts.token(connected) else {
            self.uploads.insert(
                id,
                KeyUpload::Failed("Sign in to this account again.".into()),
            );
            cx.notify();
            return;
        };
        let provider = account_provider(&connected.account, self.client.clone());
        let api = connected.api_token(&token);
        let title = format!("Bonsai on {}", ssh_keys::machine_name());
        let public = key.public.clone();
        let usage = if self.signs_with(key) {
            KeyUse::SignInAndSigning
        } else {
            KeyUse::SignIn
        };
        self.uploads.insert(id.clone(), KeyUpload::Adding);
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.add_ssh_key(&api, &title, &public, usage).await;
            let _ = this.update(cx, |this, cx| {
                let upload = match result {
                    Ok(()) => KeyUpload::Added(usage),
                    Err(error) => KeyUpload::Failed(error.to_string().into()),
                };
                this.uploads.insert(id, upload);
                cx.notify();
            });
        }));
    }

    /// Checks whether `host` accepts one of the keys over SSH.
    pub fn test_connection(&mut self, host: String, cx: &mut Context<Self>) {
        self.connections.insert(host.clone(), None);
        cx.notify();
        let probe = host.clone();
        let task = cx.background_spawn(async move { ssh_keys::test_connection(&probe) });
        self.finish_connection(host, task, cx);
    }

    /// Remembers the keys `host` offered as trusted, then checks it again.
    /// Only for keys the person was shown.
    pub fn trust_host(&mut self, host: String, cx: &mut Context<Self>) {
        let Some(Some(Err(ssh_keys::ConnectionError::UnknownHost(keys)))) =
            self.connections.get(&host).cloned()
        else {
            return;
        };
        self.connections.insert(host.clone(), None);
        cx.notify();
        let probe = host.clone();
        let task = cx.background_spawn(async move { ssh_keys::trust_host(&probe, &keys) });
        self.finish_connection(host, task, cx);
    }

    fn finish_connection(
        &mut self,
        host: String,
        task: Task<Result<String, ssh_keys::ConnectionError>>,
        cx: &mut Context<Self>,
    ) {
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.connections.insert(host, Some(result.map(Into::into)));
                cx.notify();
            });
        }));
    }

    /// Replaces how the sheet looks for an existing sign-in.
    pub fn set_finder(&mut self, finder: Finder) {
        self.finder = finder;
    }

    /// The sign-in found on this Mac for the provider and host being added.
    #[must_use]
    pub fn found(&self) -> Option<&Found> {
        self.found.as_ref()
    }

    #[must_use]
    pub fn accounts(&self) -> &[Connected] {
        self.accounts.list()
    }

    #[must_use]
    pub fn status(&self, key: &TokenKey) -> Option<&Status> {
        self.statuses.get(key)
    }

    /// What the host says about an account's token, once it's checked.
    #[must_use]
    pub fn token_info(&self, key: &TokenKey) -> Option<&TokenInfo> {
        self.health.get(key)
    }

    /// Counts tokens' days left from `now` (seconds since the epoch)
    /// instead of the clock.
    pub fn set_now(&mut self, now: u64, cx: &mut Context<Self>) {
        self.now = Some(now);
        cx.notify();
    }

    fn now(&self) -> u64 {
        self.now.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        })
    }

    /// The lines under an account about its token: kind and scopes, when
    /// it expires, and what it can't do. Each with how loud it is.
    #[must_use]
    pub fn health_lines(&self, key: &TokenKey) -> Vec<(Tone, String)> {
        let Some(info) = self.health.get(key) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let kind = info.kind.label();
        match (&info.scopes, kind) {
            (Some(scopes), kind) => {
                let scopes = if scopes.is_empty() {
                    "no scopes".to_owned()
                } else {
                    format!("Scopes: {}", scopes.join(", "))
                };
                lines.push((
                    Tone::Muted,
                    kind.map_or_else(|| scopes.clone(), |kind| format!("{kind} · {scopes}")),
                ));
            }
            (None, kind) => {
                let note = info.note.clone().unwrap_or_default();
                lines.push((
                    Tone::Muted,
                    match kind {
                        Some(kind) if !note.is_empty() => format!("{kind} · {note}"),
                        Some(kind) => kind.to_owned(),
                        None => note,
                    },
                ));
            }
        }
        match (info.expiry, info.days_left(self.now())) {
            (_, Some(days)) if days < 0 => lines.push((
                Tone::Error,
                if days == -1 {
                    "Expired today. Create a new token and sign in again.".to_owned()
                } else if days == -2 {
                    "Expired yesterday. Create a new token and sign in again.".to_owned()
                } else {
                    format!(
                        "Expired {} days ago. Create a new token and sign in again.",
                        -days - 1
                    )
                },
            )),
            (_, Some(days)) => lines.push((
                if days < 14 {
                    Tone::Warning
                } else {
                    Tone::Muted
                },
                match days {
                    0 => "Expires today".to_owned(),
                    1 => "Expires tomorrow".to_owned(),
                    days => format!("Expires in {days} days"),
                },
            )),
            (Expiry::Never, None) => lines.push((Tone::Muted, "Doesn't expire".to_owned())),
            _ => {}
        }
        lines.extend(
            info.shortfalls
                .iter()
                .map(|shortfall| (Tone::Warning, shortfall.text())),
        );
        lines
    }

    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Checks every account's token against its provider.
    pub fn check_all(&mut self, cx: &mut Context<Self>) {
        for connected in self.accounts.list().to_vec() {
            self.check(connected, cx);
        }
    }

    fn check(&mut self, connected: Connected, cx: &mut Context<Self>) {
        let key = connected.key();
        let Some(token) = self.replay_token(&connected) else {
            self.statuses.insert(key, Status::Missing);
            return;
        };
        self.statuses.insert(key.clone(), Status::Checking);
        self.health.remove(&key);
        let provider = account_provider(&connected.account, self.client.clone());
        let api = connected.api_token(&token);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.current_user(&api).await;
            let _ = this.update(cx, |this, cx| {
                let status = match result {
                    Ok(_) => {
                        this.read_token_info(&connected, cx);
                        Status::Connected
                    }
                    Err(Error::Unauthorized(_)) => Status::Expired,
                    Err(error) => Status::Unreachable(error.to_string().into()),
                };
                this.statuses.insert(key, status);
                cx.notify();
            });
        }));
    }

    /// The account's token, or an empty one while requests are replayed
    /// (debug builds, for screenshots).
    fn replay_token(&self, connected: &Connected) -> Option<Secret> {
        self.accounts
            .token(connected)
            .or_else(|| crate::http::replaying().then(|| Secret::new("")))
    }

    /// Asks the account's host what its token may do and until when.
    fn read_token_info(&mut self, connected: &Connected, cx: &mut Context<Self>) {
        let Some(token) = self.replay_token(connected) else {
            return;
        };
        let key = connected.key();
        let provider = account_provider(&connected.account, self.client.clone());
        let api = connected.api_token(&token);
        self.tasks.push(cx.spawn(async move |this, cx| {
            // Best effort: a token whose host can't say shows no line.
            if let Ok(info) = provider.token_info(&api).await {
                let _ = this.update(cx, |this, cx| {
                    this.health.insert(key, info);
                    cx.notify();
                });
            }
        }));
    }

    pub fn show_add(&mut self, kind: ProviderKind, window: &mut Window, cx: &mut Context<Self>) {
        self.kind = kind;
        self.phase = Phase::Add;
        self.token = None;
        self.error = None;
        self.host.update(cx, |input, cx| {
            input.set_value(default_host(kind), window, cx);
        });
        self.look_up(cx);
        cx.notify();
    }

    /// Looks for a sign-in this Mac already has for the provider and host.
    fn look_up(&mut self, cx: &mut Context<Self>) {
        self.found = None;
        let kind = self.kind;
        let host = self.host_value(cx);
        let finder = self.finder.clone();
        let task = cx.background_spawn(async move { finder(kind, &host) });
        self.lookup = Some(cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                this.found = found;
                cx.notify();
            });
        }));
    }

    /// Signs in with the sign-in found on this Mac.
    pub fn use_found(&mut self, cx: &mut Context<Self>) {
        let Some(found) = self.found.clone() else {
            return;
        };
        let host = self.host_value(cx);
        self.finish_sign_in(self.kind, host, SignInMethod::Token, found.token, cx);
    }

    pub fn set_token(&mut self, token: Secret, cx: &mut Context<Self>) {
        self.token = Some(token);
        self.error = None;
        cx.notify();
    }

    fn paste_token(&mut self, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .map_or_default(|t| t.trim().to_owned());
        if text.is_empty() || text.contains(char::is_whitespace) {
            self.error = Some("The clipboard doesn't hold a token.".into());
            cx.notify();
        } else {
            self.set_token(Secret::new(text), cx);
        }
    }

    fn host_value(&self, cx: &gpui_kit::App) -> String {
        if self.kind == ProviderKind::AzureDevOps {
            return azure_host(&self.host.read(cx).value());
        }
        let host = self.host.read(cx).value().trim().to_ascii_lowercase();
        let host = host
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .to_owned();
        if host.is_empty() {
            default_host(self.kind).to_owned()
        } else {
            host
        }
    }

    fn email_value(&self, cx: &gpui_kit::App) -> String {
        self.email.read(cx).value().trim().to_owned()
    }

    #[must_use]
    pub fn can_sign_in(&self, cx: &gpui_kit::App) -> bool {
        self.token.is_some()
            && match self.kind {
                ProviderKind::Bitbucket => self.email_value(cx).contains('@'),
                ProviderKind::AzureDevOps => !self.host_value(cx).ends_with('/'),
                _ => true,
            }
    }

    /// Checks the pasted token with the provider and saves the account.
    pub fn sign_in(&mut self, cx: &mut Context<Self>) {
        if !self.can_sign_in(cx) {
            return;
        }
        let Some(token) = self.token.clone() else {
            return;
        };
        let kind = self.kind;
        let host = self.host_value(cx);
        let method = if kind == ProviderKind::Bitbucket {
            SignInMethod::ApiToken {
                email: self.email_value(cx),
            }
        } else {
            SignInMethod::Token
        };
        self.finish_sign_in(kind, host, method, token, cx);
    }

    fn finish_sign_in(
        &mut self,
        kind: ProviderKind,
        host: String,
        method: SignInMethod,
        token: Secret,
        cx: &mut Context<Self>,
    ) {
        self.phase = Phase::Working(format!("Checking the token with {}…", kind.name()).into());
        self.error = None;
        let provider = provider(kind, &host, self.client.clone());
        let from = self
            .found
            .as_ref()
            .filter(|found| found.token == token)
            .map(|found| found.source);
        // The placeholder account only shapes the API credential.
        let api = match &method {
            SignInMethod::ApiToken { email } => format!("{email}:{}", token.expose()),
            _ => token.expose().to_owned(),
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.current_user(&api).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(account) => {
                        let connected = Connected { account, method };
                        match this.accounts.add(connected.clone(), &token) {
                            Ok(()) => {
                                this.statuses.insert(connected.key(), Status::Connected);
                                this.phase = Phase::List;
                                this.token = None;
                                this.read_token_info(&connected, cx);
                            }
                            Err(error) => {
                                this.error = Some(error.into());
                                this.phase = Phase::Add;
                            }
                        }
                    }
                    Err(error) => {
                        this.error = Some(match error {
                            Error::Unauthorized(_) if from.is_some() => format!(
                                "{} refused the sign-in from {}. Create a token below instead.",
                                kind.name(),
                                from.map_or("", |source| source.label()),
                            )
                            .into(),
                            Error::Unauthorized(_) => {
                                "That token was refused. Check it hasn't expired and has the scopes listed above.".into()
                            }
                            other => other.to_string().into(),
                        });
                        this.phase = Phase::Add;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// GitHub's device flow: show a code, open the browser, and poll.
    pub fn start_device_flow(&mut self, cx: &mut Context<Self>) {
        let Some(client_id) = GITHUB_CLIENT_ID else {
            return;
        };
        let host = self.host_value(cx);
        let client = self.client.clone();
        self.phase = Phase::Working("Asking GitHub for a sign-in code…".into());
        self.error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let github = if host == "github.com" {
                GitHub::new(client)
            } else {
                GitHub::enterprise(client, &host)
            };
            let code = match github.start_device_flow(client_id).await {
                Ok(code) => code,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.error = Some(error.to_string().into());
                        this.phase = Phase::Add;
                        cx.notify();
                    });
                    return;
                }
            };
            let mut interval = code.interval.max(1);
            let _ = this.update(cx, |this, cx| {
                cx.open_url(&code.verification_uri);
                this.phase = Phase::Device(code.clone());
                cx.notify();
            });
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(interval))
                    .await;
                // Stop when the user left this step.
                let waiting = this
                    .update(cx, |this, _| matches!(this.phase, Phase::Device(_)))
                    .unwrap_or(false);
                if !waiting {
                    return;
                }
                let outcome = match github.poll_device(client_id, &code.device_code).await {
                    Ok(DevicePoll::Pending) => continue,
                    Ok(DevicePoll::SlowDown(seconds)) => {
                        interval = seconds;
                        continue;
                    }
                    Ok(DevicePoll::Token(token)) => Ok(token),
                    Ok(DevicePoll::Expired) => Err("The code expired. Start again.".to_owned()),
                    Ok(DevicePoll::Denied) => {
                        Err("The sign-in was cancelled on GitHub.".to_owned())
                    }
                    Err(error) => Err(error.to_string()),
                };
                let _ = this.update(cx, |this, cx| match outcome {
                    Ok(token) => this.finish_sign_in(
                        ProviderKind::GitHub,
                        host.clone(),
                        SignInMethod::Token,
                        Secret::new(token),
                        cx,
                    ),
                    Err(message) => {
                        this.error = Some(message.into());
                        this.phase = Phase::Add;
                        cx.notify();
                    }
                });
                return;
            }
        }));
        cx.notify();
    }

    pub fn sign_out(&mut self, key: &TokenKey, cx: &mut Context<Self>) {
        if let Err(error) = self.accounts.remove(key) {
            self.error = Some(error.into());
        }
        self.statuses.remove(key);
        cx.notify();
    }

    fn token_page(&self, cx: &gpui_kit::App) -> (String, &'static str) {
        let host = self.host_value(cx);
        match self.kind {
            ProviderKind::GitHub => (
                format!(
                    "https://{host}/settings/tokens/new?scopes=repo,read:org,workflow,write:public_key,write:ssh_signing_key&description=Bonsai"
                ),
                "The page opens with the scopes Bonsai needs, repo, read:org, workflow, write:public_key and write:ssh_signing_key, already ticked.",
            ),
            ProviderKind::GitLab => (
                format!(
                    "https://{host}/-/user_settings/personal_access_tokens?name=Bonsai&scopes=api,read_user,write_repository"
                ),
                "The page opens with the scopes Bonsai needs, api, read_user and write_repository, already ticked.",
            ),
            ProviderKind::Gitea => (
                format!("https://{host}/user/settings/applications"),
                "Under Generate New Token, give it read and write access to repository, issue and user, and read access to organization.",
            ),
            ProviderKind::Bitbucket => (
                "https://id.atlassian.com/manage-profile/security/api-tokens".to_owned(),
                "Choose Create API token with scopes, then allow reading and writing repositories.",
            ),
            ProviderKind::AzureDevOps => (
                if host.ends_with('/') {
                    format!("https://{host}")
                } else {
                    format!("https://{host}/_usersSettings/tokens")
                },
                "Choose New Token, then give it Code (Read & write) and Build (Read & execute).",
            ),
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let mut cards = div().flex().flex_col().gap(px(10.));
        for kind in [
            ProviderKind::GitHub,
            ProviderKind::GitLab,
            ProviderKind::Bitbucket,
            ProviderKind::Gitea,
            ProviderKind::AzureDevOps,
        ] {
            cards = cards.child(self.render_provider(kind, &theme, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("accounts.title", cx).child("Accounts"))
            .child(dialog_description("accounts.description", cx).child(
                "Browse, clone and publish repositories with your accounts. Git uses an account's token for HTTPS remotes on its host.",
            ))
            .child(cards)
            .child(self.render_keys_row(&theme, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(
                        lucide(LucideIcon::LockKeyhole)
                            .size(px(12.))
                            .text_color(theme.colors.muted_foreground),
                    )
                    .child("Tokens stay in your Keychain."),
            )
            .child(
                dialog_footer(cx).child(
                    Button::new("accounts.done")
                        .label("Done")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountsEvent::Dismissed))),
                ),
            )
            .into_any_element()
    }

    /// One provider's card: its mark, what it covers, its connected accounts
    /// and a button to add one.
    fn render_provider(
        &self,
        kind: ProviderKind,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        let (mark, color, caption) = match kind {
            ProviderKind::GitHub => (
                "GH",
                gpui_kit::rgb(0x0024_292f),
                "github.com or GitHub Enterprise",
            ),
            ProviderKind::GitLab => (
                "GL",
                gpui_kit::rgb(0x00e2_4329),
                "gitlab.com or a self-managed GitLab",
            ),
            ProviderKind::Bitbucket => ("BB", gpui_kit::rgb(0x0000_52cc), "bitbucket.org"),
            ProviderKind::Gitea => (
                "GT",
                gpui_kit::rgb(0x0060_9926),
                "Codeberg, or your own Gitea or Forgejo",
            ),
            ProviderKind::AzureDevOps => (
                "AZ",
                gpui_kit::rgb(0x0000_78d4),
                "dev.azure.com or Azure DevOps Server",
            ),
        };
        // GitHub's near-black mark would vanish on a dark card.
        let github_inverted =
            kind == ProviderKind::GitHub && theme.mode == crate::ui::theme::ThemeMode::Dark;
        let connected: Vec<(usize, &Connected)> = self
            .accounts
            .list()
            .iter()
            .enumerate()
            .filter(|(_, connected)| connected.account.kind == kind)
            .collect();
        let header = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .size(px(32.))
                    .flex_none()
                    .rounded(px(8.))
                    .bg(if github_inverted {
                        gpui_kit::rgb(0x00f0_f6fc)
                    } else {
                        color
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::BOLD)
                    .text_color(if github_inverted {
                        color
                    } else {
                        gpui_kit::rgb(0x00ff_ffff)
                    })
                    .child(mark),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(kind.name()),
                    )
                    .child(div().text_xs().text_color(c.muted_foreground).child(
                        if connected.is_empty() {
                            caption.to_owned()
                        } else if connected.len() == 1 {
                            "1 account".to_owned()
                        } else {
                            format!("{} accounts", connected.len())
                        },
                    )),
            )
            .child(
                Button::new(SharedString::from(format!("accounts.add.{}", kind.name())))
                    // Four green buttons in a row shout; the sheet's one
                    // primary action is Done.
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label(if connected.is_empty() {
                        "Connect…"
                    } else {
                        "Add Another"
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.show_add(kind, window, cx)),
                    ),
            );
        let mut card = div()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(c.border)
            .child(div().p(px(12.)).child(header));
        for (i, connected) in connected {
            card = card.child(self.render_account(i, connected, theme, cx));
        }
        card
    }

    fn render_account(
        &self,
        i: usize,
        connected: &Connected,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        let key = connected.key();
        let account = &connected.account;
        let (status, color, icon) = match self.statuses.get(&key) {
            Some(Status::Connected) => ("Connected".to_owned(), c.success, LucideIcon::CircleCheck),
            Some(Status::Expired) => (
                "Token expired".to_owned(),
                c.destructive,
                LucideIcon::CircleExclamationPoint,
            ),
            Some(Status::Missing) => (
                "Token missing".to_owned(),
                c.destructive,
                LucideIcon::CircleExclamationPoint,
            ),
            Some(Status::Unreachable(e)) => (
                e.to_string(),
                c.warning,
                LucideIcon::TriangleExclamationPoint,
            ),
            Some(Status::Checking) | None => (
                "Checking…".to_owned(),
                c.muted_foreground,
                LucideIcon::LoaderCircle,
            ),
        };
        let needs_sign_in = matches!(
            self.statuses.get(&key),
            Some(Status::Expired | Status::Missing)
        );
        let name = account
            .display_name
            .clone()
            .unwrap_or_else(|| account.username.clone());
        let kind = account.kind;
        let host = provider_host(account);
        let health = if matches!(self.statuses.get(&key), Some(Status::Connected)) {
            self.health_lines(&key)
        } else {
            Vec::new()
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .py(px(10.))
            .border_t_1()
            .border_color(c.border)
            .child(crate::avatar::avatar(
                &name,
                &format!("{}@{}", account.username, account.host),
                px(28.),
                theme.mode == crate::ui::theme::ThemeMode::Dark,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .child(div().text_sm().child(name.clone()))
                            .when(name != account.username, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(format!("@{}", account.username)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(lucide(icon).size(px(11.)).flex_none().text_color(color))
                            .child(div().text_color(color).child(status))
                            .child(format!("· {}", provider_host(account))),
                    )
                    .children(health.into_iter().map(|(tone, line)| {
                        let (color, icon) = match tone {
                            Tone::Muted => (c.muted_foreground, None),
                            Tone::Warning => {
                                (c.warning, Some(LucideIcon::TriangleExclamationPoint))
                            }
                            Tone::Error => {
                                (c.destructive, Some(LucideIcon::CircleExclamationPoint))
                            }
                        };
                        div()
                            .flex()
                            .items_start()
                            .gap(px(4.))
                            .mt(px(2.))
                            .text_xs()
                            .text_color(color)
                            .when_some(icon, |this, icon| {
                                this.child(
                                    lucide(icon)
                                        .size(px(11.))
                                        .flex_none()
                                        .mt(px(2.))
                                        .text_color(color),
                                )
                            })
                            .child(div().min_w_0().child(line))
                    })),
            )
            .when(needs_sign_in, |this| {
                this.child(
                    Button::new(("accounts.again", i))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Sign In")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_add(kind, window, cx);
                            this.host.update(cx, |input, cx| {
                                input.set_value(host.clone(), window, cx);
                            });
                        })),
                )
            })
            .child(
                Button::new(("accounts.sign-out", i))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .label("Sign Out")
                    .on_click(cx.listener(move |this, _, _, cx| this.sign_out(&key, cx))),
            )
    }

    /// The SSH Keys entry under the providers: how many keys this Mac has.
    fn render_keys_row(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let c = &theme.colors;
        let caption = match self.keys.len() {
            0 => "None on this Mac yet. Remotes like git@github.com need one.".to_owned(),
            1 => "1 key on this Mac".to_owned(),
            n => format!("{n} keys on this Mac"),
        };
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(c.border)
            .child(
                div()
                    .size(px(32.))
                    .flex_none()
                    .rounded(px(8.))
                    .bg(c.muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        lucide(LucideIcon::KeyRound)
                            .size(px(16.))
                            .text_color(c.foreground),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child("SSH Keys"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(caption),
                    ),
            )
            .child(
                Button::new("accounts.ssh-keys")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Manage")
                    .on_click(cx.listener(|this, _, _, cx| this.show_keys(cx))),
            )
    }

    fn render_keys(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let accounts: Vec<Connected> = self.accounts.list().to_vec();
        let mut list = div().flex().flex_col().gap(px(10.));
        if self.keys.is_empty() {
            list = list.child(
                div()
                    .p(px(16.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(c.border)
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(if self.generating {
                        "Creating a key…"
                    } else {
                        "There are no SSH keys in ~/.ssh. Create one, then add it to your accounts."
                    }),
            );
        }
        for (k, key) in self.keys.iter().enumerate() {
            let public = key.public.clone();
            let mut card = div()
                .flex()
                .flex_col()
                .rounded(px(10.))
                .border_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .p(px(12.))
                        .child(
                            lucide(LucideIcon::KeyRound)
                                .size(px(14.))
                                .flex_none()
                                .text_color(c.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .child(key.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(c.muted_foreground)
                                                .truncate()
                                                .child(if key.comment.is_empty() {
                                                    key.kind.clone()
                                                } else {
                                                    format!("{} · {}", key.kind, key.comment)
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(theme.fonts.mono.clone())
                                        .text_color(c.muted_foreground)
                                        .truncate()
                                        .child(key.fingerprint.clone()),
                                ),
                        )
                        .child(if self.signs_with(key) {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(c.muted)
                                .text_xs()
                                .text_color(c.success)
                                .child(
                                    lucide(LucideIcon::BadgeCheck)
                                        .size(px(12.))
                                        .text_color(c.success),
                                )
                                .child("Signs commits")
                                .into_any_element()
                        } else {
                            let signer = key.clone();
                            Button::new(("accounts.key.sign", k))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Sign Commits")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.sign_with(&signer, cx);
                                }))
                                .into_any_element()
                        })
                        .child(
                            Button::new(("accounts.key.copy", k))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Copy")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        public.clone(),
                                    ));
                                }),
                        ),
                );
            for (a, connected) in accounts.iter().enumerate() {
                card = card.child(self.render_key_account(k, a, key, connected, &theme, cx));
            }
            list = list.child(card);
        }
        let mut hosts: Vec<String> = accounts
            .iter()
            .filter(|connected| connected.account.kind != ProviderKind::Bitbucket)
            .map(|connected| match connected.account.kind {
                // Azure DevOps serves Git over SSH from its own host.
                ProviderKind::AzureDevOps
                    if connected.account.host == bonsai_providers::azure::HOST =>
                {
                    "ssh.dev.azure.com".to_owned()
                }
                // Azure DevOps Server's own host, on its SSH port.
                ProviderKind::AzureDevOps => connected
                    .account
                    .host
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                _ => connected.account.host.clone(),
            })
            .collect();
        if accounts
            .iter()
            .any(|connected| connected.account.kind == ProviderKind::Bitbucket)
        {
            hosts.push("bitbucket.org".to_owned());
        }
        hosts.dedup();
        if hosts.is_empty() {
            hosts.push("github.com".to_owned());
        }
        let mut checks = div()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(c.border);
        for (h, host) in hosts.into_iter().enumerate() {
            let (text, color) = match self.connections.get(&host) {
                None => ("Not checked".to_owned(), c.muted_foreground),
                Some(None) => ("Connecting…".to_owned(), c.muted_foreground),
                Some(Some(Ok(greeting))) => (greeting.to_string(), c.success),
                Some(Some(Err(ssh_keys::ConnectionError::UnknownHost(keys)))) => (
                    keys.first().map_or_else(
                        || "SSH doesn't know this host yet.".to_owned(),
                        |key| {
                            format!(
                                "New host. Compare its {} fingerprint with the one the host publishes before trusting it.",
                                key.kind
                            )
                        },
                    ),
                    c.warning,
                ),
                Some(Some(Err(error))) => (error.to_string(), c.destructive),
            };
            let probe = host.clone();
            let trust = host.clone();
            let new_host = matches!(
                self.connections.get(&host),
                Some(Some(Err(ssh_keys::ConnectionError::UnknownHost(keys)))) if !keys.is_empty()
            );
            let published = ssh_keys::published_fingerprints(&host).filter(|_| new_host);
            let fingerprint = match self.connections.get(&host) {
                Some(Some(Err(ssh_keys::ConnectionError::UnknownHost(keys)))) => {
                    keys.first().map(|key| key.fingerprint.clone())
                }
                _ => None,
            };
            let test_button = Button::new(("accounts.key.test", h))
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .label(if new_host { "Test Again" } else { "Test" })
                .disabled(matches!(self.connections.get(&host), Some(None)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.test_connection(probe.clone(), cx);
                }));
            let trust_row = fingerprint.map(|fingerprint| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_family(theme.fonts.mono.clone())
                            .child(fingerprint),
                    )
                    .when_some(published, |row, page| {
                        row.child(
                            Button::new(("accounts.key.published", h))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Published Keys")
                                .on_click(move |_, _, cx| cx.open_url(page)),
                        )
                    })
                    .child(
                        Button::new(("accounts.key.trust", h))
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Trust Host")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.trust_host(trust.clone(), cx);
                            })),
                    )
            });
            checks = checks.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(10.))
                    .when(h > 0, |row| row.border_t_1().border_color(c.border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_sm().child(format!("git@{host}")))
                                    .child(div().text_xs().text_color(color).child(text)),
                            )
                            .child(test_button),
                    )
                    .children(trust_row),
            );
        }
        let section = |title: &'static str, icon: LucideIcon| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(c.muted_foreground)
                .child(lucide(icon).size(px(12.)).text_color(c.muted_foreground))
                .child(title)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("accounts.keys.title", cx).child("SSH Keys"))
            .child(dialog_description("accounts.keys.description", cx).child(
                "Git uses an SSH key for remotes like git@github.com:owner/repo. Add a key to your account once and every SSH remote on that host can use it.",
            ))
            .child(section("On this Mac", LucideIcon::Laptop))
            .child(list)
            .child(section("Check Connection", LucideIcon::Plug))
            .child(checks)
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .when(self.can_generate_key(), |footer| {
                        footer.child(
                            Button::new("accounts.key.create")
                                .variant(ButtonVariant::Outline)
                                .label(if self.generating {
                                    "Creating…"
                                } else {
                                    "Create Key"
                                })
                                .disabled(self.generating)
                                .on_click(cx.listener(|this, _, _, cx| this.generate_key(cx))),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("accounts.keys.back")
                            .variant(ButtonVariant::Outline)
                            .label("Back")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.phase = Phase::List;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("accounts.keys.done")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountsEvent::Dismissed))),
                    ),
            )
            .into_any_element()
    }

    /// One account under a key: add the key to it, or where that got to.
    fn render_key_account(
        &self,
        k: usize,
        a: usize,
        key: &SshKey,
        connected: &Connected,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        let account = &connected.account;
        let upload = self.upload(&key.fingerprint, &connected.key()).cloned();
        let can_add = account_provider(account, self.client.clone()).can_add_ssh_key();
        let page = ssh_keys::keys_page(account.kind, &provider_host(account));
        let (note, color) = match &upload {
            Some(KeyUpload::Adding) => ("Adding…".to_owned(), c.muted_foreground),
            Some(KeyUpload::Added(KeyUse::SignIn)) => ("Added".to_owned(), c.success),
            Some(KeyUpload::Added(KeyUse::SignInAndSigning)) => {
                ("Added for sign-in and signing".to_owned(), c.success)
            }
            Some(KeyUpload::Failed(error)) => (error.to_string(), c.destructive),
            None if can_add => (String::new(), c.muted_foreground),
            None => (
                format!("Add it on {}'s website.", account.kind.name()),
                c.muted_foreground,
            ),
        };
        let signing = self.signs_with(key);
        // A key added for sign-in only can be added again for signing.
        let done = match upload {
            Some(KeyUpload::Added(KeyUse::SignInAndSigning)) => true,
            Some(KeyUpload::Added(KeyUse::SignIn)) => !signing,
            _ => false,
        };
        let key = key.clone();
        let target = connected.clone();
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .border_t_1()
            .border_color(c.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_xs().child(format!(
                        "{} · @{}",
                        account.kind.name(),
                        account.username
                    )))
                    .when(!note.is_empty(), |this| {
                        this.child(div().text_xs().text_color(color).child(note))
                    }),
            )
            .when(
                !can_add || matches!(upload, Some(KeyUpload::Failed(_))),
                |this| {
                    this.child(
                        Button::new(("accounts.key.page", k * 100 + a))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label("Open Website")
                            .on_click(move |_, _, cx| cx.open_url(&page)),
                    )
                },
            )
            .when(can_add && !done, |this| {
                this.child(
                    Button::new(("accounts.key.add", k * 100 + a))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label(if signing {
                            "Add for Signing"
                        } else {
                            "Add to Account"
                        })
                        .disabled(upload == Some(KeyUpload::Adding))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.add_key(&key, &target, cx);
                        })),
                )
            })
    }

    fn render_add(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let (page, scopes) = self.token_page(cx);
        let kind = self.kind;
        let pasted = self
            .token
            .as_ref()
            .map(|token| token.expose().chars().count());
        let device = kind == ProviderKind::GitHub && GITHUB_CLIENT_ID.is_some();
        let step = |n: usize, done: bool, title: String, body: gpui_kit::AnyElement| {
            div()
                .flex()
                .gap(px(12.))
                .child(
                    div()
                        .size(px(22.))
                        .flex_none()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .when(done, |this| {
                            this.bg(c.success).child(
                                lucide(LucideIcon::Check)
                                    .size(px(12.))
                                    .text_color(c.success_foreground),
                            )
                        })
                        .when(!done, |this| {
                            this.bg(c.muted)
                                .text_color(c.foreground)
                                .child(n.to_string())
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(title),
                        )
                        .child(body),
                )
        };
        let where_field = if kind == ProviderKind::Bitbucket {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Atlassian account email"),
                )
                .child(Input::new(&self.email).aria_label("Email"))
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().text_xs().text_color(c.muted_foreground).child(
                    if kind == ProviderKind::AzureDevOps {
                        "Organization or collection URL"
                    } else {
                        "Host"
                    },
                ))
                .child(
                    Input::new(&self.host).aria_label(if kind == ProviderKind::AzureDevOps {
                        "Organization or collection URL"
                    } else {
                        "Host"
                    }),
                )
                .when(kind == ProviderKind::AzureDevOps, |this| {
                    this.child(div().text_xs().text_color(c.muted_foreground).child(
                        "Type your organization after dev.azure.com/, or paste your Azure DevOps Server collection's URL, such as https://tfs.example.com/tfs/DefaultCollection.",
                    ))
                })
        };
        let create = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_xs().text_color(c.muted_foreground).child(scopes))
            .child(
                div().flex().child(
                    Button::new("accounts.create-token")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label(format!("Open {} Token Page", kind.name()))
                        .on_click(move |_, _, cx| cx.open_url(&page)),
                ),
            );
        let paste = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                Button::new("accounts.paste")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label(if pasted.is_some() {
                        "Paste Again"
                    } else {
                        "Paste Token"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.paste_token(cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(
                        lucide(LucideIcon::KeyRound)
                            .size(px(12.))
                            .text_color(c.muted_foreground),
                    )
                    .child(match pasted {
                        Some(count) => format!("Token pasted, {count} characters, hidden"),
                        None => "Bonsai reads it from the clipboard".to_owned(),
                    }),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("accounts.add.title", cx).child(format!("Connect {}", kind.name())))
            .child(
                dialog_description("accounts.add.description", cx).child(format!(
                    "Bonsai signs in to {} with {} and keeps it in your Keychain.",
                    kind.name(),
                    if kind == ProviderKind::Bitbucket {
                        "an API token"
                    } else {
                        "a personal access token"
                    }
                )),
            )
            .child(where_field)
            .when_some(self.found.as_ref().map(|found| found.source), |this, source| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .p(px(10.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.muted)
                        .child(
                            lucide(LucideIcon::KeyRound)
                                .size(px(16.))
                                .text_color(c.foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .child(format!(
                                            "This Mac is already signed in to {}",
                                            kind.name()
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(format!(
                                            "Found in {}. Bonsai checks it, then keeps a copy in your Keychain.",
                                            source.label()
                                        )),
                                ),
                        )
                        .child(
                            Button::new("accounts.use-found")
                                .size(ButtonSize::Sm)
                                .label("Use It")
                                .on_click(cx.listener(|this, _, _, cx| this.use_found(cx))),
                        ),
                )
            })
            .child(step(
                1,
                false,
                format!("Create a token on {}", kind.name()),
                create.into_any_element(),
            ))
            .child(step(
                2,
                pasted.is_some(),
                "Copy it, then paste it here".to_owned(),
                paste.into_any_element(),
            ))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .text_color(c.destructive)
                        .child(
                            lucide(LucideIcon::CircleExclamationPoint)
                                .size(px(12.))
                                .text_color(c.destructive),
                        )
                        .child(error),
                )
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("accounts.back")
                            .variant(ButtonVariant::Outline)
                            .label("Back")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.phase = Phase::List;
                                this.token = None;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .when(device, |this| {
                        this.child(
                            Button::new("accounts.browser")
                                .variant(ButtonVariant::Outline)
                                .label("Use Browser")
                                .on_click(cx.listener(|this, _, _, cx| this.start_device_flow(cx))),
                        )
                    })
                    .child(
                        Button::new("accounts.sign-in")
                            .label("Sign In")
                            .disabled(!self.can_sign_in(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_device(&self, code: &DeviceCode, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let user_code = code.user_code.clone();
        let uri = code.verification_uri.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("accounts.device.title", cx).child("Finish in Your Browser"))
            .child(
                dialog_description("accounts.device.description", cx)
                    .child("Enter this code on GitHub. Bonsai signs in as soon as you approve it."),
            )
            .child(
                div()
                    .font_family(theme.fonts.mono.clone())
                    .text_xl()
                    .child(code.user_code.clone()),
            )
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("accounts.device.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.phase = Phase::Add;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("accounts.device.copy")
                            .variant(ButtonVariant::Outline)
                            .label("Copy Code")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(user_code.clone()));
                            }),
                    )
                    .child(
                        Button::new("accounts.device.open")
                            .label("Open GitHub")
                            .on_click(move |_, _, cx| cx.open_url(&uri)),
                    ),
            )
            .into_any_element()
    }
}

impl Render for AccountsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        match self.phase.clone() {
            Phase::List => self.render_list(cx),
            Phase::Add => self.render_add(cx),
            Phase::Device(code) => self.render_device(&code, cx),
            Phase::Keys => self.render_keys(cx),
            Phase::Working(message) => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(dialog_title("accounts.working.title", cx).child("Accounts"))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.colors.muted_foreground)
                        .child(message),
                )
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use bonsai_keychain::{MemoryStore, TokenStore};
    use bonsai_providers::{BoxFuture, Request, Response};
    use gpui_kit::TestAppContext;

    use super::*;
    use crate::accounts::accounts_path;

    #[test]
    fn reads_an_organization_or_a_server_collection() {
        for typed in [
            "fabrikam",
            "dev.azure.com/fabrikam",
            "https://dev.azure.com/Fabrikam/Fiber/_git/app",
            "fabrikam.visualstudio.com",
        ] {
            assert_eq!(azure_host(typed), "dev.azure.com/fabrikam", "{typed}");
        }
        for typed in [
            "",
            "dev.azure.com/",
            "https://dev.azure.com",
            "http://tfs.example.com/tfs/DefaultCollection",
        ] {
            assert_eq!(azure_host(typed), "dev.azure.com/", "{typed}");
        }
        for typed in [
            "https://tfs.fabrikam.example/tfs/DefaultCollection",
            "tfs.fabrikam.example/tfs/DefaultCollection/",
            "https://ada@TFS.fabrikam.example:443/tfs/DefaultCollection/_settings",
        ] {
            assert_eq!(
                azure_host(typed),
                "tfs.fabrikam.example/tfs/DefaultCollection",
                "{typed}"
            );
        }
        assert_eq!(
            azure_host("https://devops.example.com:8443/Default%20Collection"),
            "devops.example.com:8443/Default%20Collection"
        );
        // A server without a collection can't sign in yet.
        assert_eq!(
            azure_host("https://tfs.fabrikam.example/"),
            "tfs.fabrikam.example/"
        );
    }

    /// Answers /user by the bearer token: `good` is Ada, anything else 401.
    struct FakeGitHub(Mutex<Vec<String>>);

    impl HttpClient for FakeGitHub {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.0.lock().unwrap().push(request.url.clone());
            let ok = request.header_value("authorization") == Some("Bearer good");
            Box::pin(async move {
                Ok(if ok {
                    Response {
                        status: 200,
                        // A classic token with some of Bonsai's scopes, due
                        // to expire on 2026-12-15.
                        headers: vec![
                            (
                                "X-OAuth-Scopes".into(),
                                "repo, read:org, write:public_key".into(),
                            ),
                            (
                                "GitHub-Authentication-Token-Expiration".into(),
                                "2026-12-15 00:00:00 UTC".into(),
                            ),
                        ],
                        body: br#"{"login":"ada","name":"Ada Lovelace","avatar_url":null}"#
                            .to_vec(),
                    }
                } else {
                    Response {
                        status: 401,
                        headers: Vec::new(),
                        body: br#"{"message":"Bad credentials"}"#.to_vec(),
                    }
                })
            })
        }
    }

    #[gpui_kit::test]
    fn signs_in_with_a_token_checks_status_and_signs_out(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let client: Arc<dyn HttpClient> = Arc::new(FakeGitHub(Mutex::new(Vec::new())));
        let path = accounts_path(dir.path());
        let accounts = Accounts::load(path.clone(), store.clone());
        let (sheet, cx) = cx
            .add_window_view(|window, cx| AccountsSheet::new(accounts, client.clone(), window, cx));

        sheet.update_in(cx, |sheet, window, cx| {
            sheet.show_add(ProviderKind::GitHub, window, cx);
            assert!(!sheet.can_sign_in(cx));
            sheet.set_token(Secret::new("bad"), cx);
            sheet.sign_in(cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.phase(), &Phase::Add);
            assert!(sheet.error().unwrap().contains("refused"));
            assert_eq!(sheet.accounts(), []);
        });

        sheet.update(cx, |sheet, cx| {
            sheet.set_token(Secret::new("good"), cx);
            sheet.sign_in(cx);
        });
        cx.run_until_parked();
        let key = TokenKey::new("github.com", "ada");
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.phase(), &Phase::List);
            assert_eq!(sheet.accounts()[0].account.username, "ada");
            assert_eq!(sheet.status(&key), Some(&Status::Connected));
        });
        assert_eq!(store.get(&key).unwrap().unwrap().expose(), "good");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("good"));

        // A revoked token shows as expired on the next check.
        store.set(&key, &Secret::new("revoked")).unwrap();
        sheet.update(cx, AccountsSheet::check_all);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.status(&key), Some(&Status::Expired));
        });

        sheet.update(cx, |sheet, cx| sheet.sign_out(&key, cx));
        assert_eq!(store.get(&key).unwrap(), None);
        sheet.read_with(cx, |sheet, _| assert_eq!(sheet.accounts(), []));
    }

    #[gpui_kit::test]
    fn shows_the_tokens_scopes_expiry_and_what_it_cant_do(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let client: Arc<dyn HttpClient> = Arc::new(FakeGitHub(Mutex::new(Vec::new())));
        let accounts = Accounts::load(accounts_path(dir.path()), store);
        let (sheet, cx) = cx
            .add_window_view(|window, cx| AccountsSheet::new(accounts, client.clone(), window, cx));
        // 2026-12-09 00:00 UTC: six days left.
        let today = 1_796_774_400;
        sheet.update_in(cx, |sheet, window, cx| {
            sheet.set_now(today, cx);
            sheet.show_add(ProviderKind::GitHub, window, cx);
            sheet.set_token(Secret::new("good"), cx);
            sheet.sign_in(cx);
        });
        cx.run_until_parked();
        let key = TokenKey::new("github.com", "ada");
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.token_info(&key).unwrap().kind, bonsai_providers::TokenKind::Unknown);
            assert_eq!(
                sheet.health_lines(&key),
                [
                    (Tone::Muted, "Scopes: repo, read:org, write:public_key".to_owned()),
                    (Tone::Warning, "Expires in 6 days".to_owned()),
                    (
                        Tone::Warning,
                        "Can't push changes to workflows in .github/workflows: add the workflow scope"
                            .to_owned()
                    ),
                    (
                        Tone::Warning,
                        "Can't add SSH signing keys: add the write:ssh_signing_key scope".to_owned()
                    ),
                ]
            );
        });
        // Further off it's no warning; past it, an error.
        sheet.update(cx, |sheet, cx| sheet.set_now(today - 30 * 86_400, cx));
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(
                sheet.health_lines(&key)[1],
                (Tone::Muted, "Expires in 36 days".to_owned())
            );
        });
        sheet.update(cx, |sheet, cx| sheet.set_now(today + 9 * 86_400, cx));
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.health_lines(&key)[1].0, Tone::Error);
            assert!(
                sheet.health_lines(&key)[1]
                    .1
                    .starts_with("Expired 3 days ago")
            );
        });
    }

    #[gpui_kit::test]
    fn lists_ssh_keys_and_adds_one_to_an_account(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(
            ssh.join("work.pub"),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f ada@example.com\n",
        )
        .unwrap();
        std::fs::write(ssh.join("known_hosts"), "").unwrap();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let fake = Arc::new(FakeGitHub(Mutex::new(Vec::new())));
        let client: Arc<dyn HttpClient> = fake.clone();
        let accounts = Accounts::load(accounts_path(dir.path()), store.clone());
        let (sheet, cx) = cx
            .add_window_view(|window, cx| AccountsSheet::new(accounts, client.clone(), window, cx));
        sheet.update_in(cx, |sheet, window, cx| {
            sheet.set_ssh_dir(ssh.clone(), cx);
            let config = dir.path().join("gitconfig");
            std::fs::write(&config, "").unwrap();
            sheet.set_git_config(config, cx);
            sheet.show_add(ProviderKind::GitHub, window, cx);
            sheet.set_token(Secret::new("good"), cx);
            sheet.sign_in(cx);
        });
        cx.run_until_parked();

        sheet.update(cx, AccountsSheet::show_keys);
        let (key, connected) = sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.phase(), &Phase::Keys);
            let names: Vec<&str> = sheet.keys().iter().map(|k| k.name.as_str()).collect();
            assert_eq!(names, ["work"]);
            assert!(sheet.can_generate_key());
            (sheet.keys()[0].clone(), sheet.accounts()[0].clone())
        });
        sheet.update(cx, |sheet, cx| sheet.add_key(&key, &connected, cx));
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(
                sheet.upload(&key.fingerprint, &connected.key()),
                Some(&KeyUpload::Added(KeyUse::SignIn))
            );
        });
        assert!(
            fake.0
                .lock()
                .unwrap()
                .iter()
                .any(|url| url == "https://api.github.com/user/keys")
        );

        // Signing with it offers to add it again, for signing.
        sheet.update(cx, |sheet, cx| {
            assert!(!sheet.signs_with(&key));
            sheet.sign_with(&key, cx);
            assert!(sheet.signs_with(&key));
            sheet.add_key(&key, &connected, cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(
                sheet.upload(&key.fingerprint, &connected.key()),
                Some(&KeyUpload::Added(KeyUse::SignInAndSigning))
            );
        });
        assert!(
            fake.0
                .lock()
                .unwrap()
                .iter()
                .any(|url| url == "https://api.github.com/user/ssh_signing_keys")
        );
    }

    #[gpui_kit::test]
    fn signs_in_with_a_sign_in_found_on_this_mac(cx: &mut TestAppContext) {
        use crate::existing_sign_in::Source;

        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let client: Arc<dyn HttpClient> = Arc::new(FakeGitHub(Mutex::new(Vec::new())));
        let accounts = Accounts::load(accounts_path(dir.path()), store.clone());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let finder: Finder = {
            let asked = asked.clone();
            Arc::new(move |kind, host: &str| {
                asked.lock().unwrap().push((kind, host.to_owned()));
                (kind == ProviderKind::GitHub && host == "github.com").then(|| Found {
                    source: Source::GitHubCli,
                    token: Secret::new("good"),
                })
            })
        };
        let (sheet, cx) = cx
            .add_window_view(|window, cx| AccountsSheet::new(accounts, client.clone(), window, cx));

        sheet.update_in(cx, |sheet, window, cx| {
            sheet.set_finder(finder);
            sheet.show_add(ProviderKind::GitLab, window, cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| assert!(sheet.found().is_none()));

        sheet.update_in(cx, |sheet, window, cx| {
            sheet.show_add(ProviderKind::GitHub, window, cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.found().unwrap().source, Source::GitHubCli);
        });
        assert!(
            asked
                .lock()
                .unwrap()
                .contains(&(ProviderKind::GitHub, "github.com".to_owned()))
        );

        sheet.update(cx, AccountsSheet::use_found);
        cx.run_until_parked();
        let key = TokenKey::new("github.com", "ada");
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.phase(), &Phase::List);
            assert_eq!(sheet.status(&key), Some(&Status::Connected));
        });
        assert_eq!(store.get(&key).unwrap().unwrap().expose(), "good");
    }

    #[gpui_kit::test]
    fn the_workspace_opens_the_sheet(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::ui::theme::init(cx);
            crate::commands::install(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            crate::workspace::Workspace::new(
                crate::session::Session::default(),
                Some(dir.path().join("session.json")),
                false,
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            let accounts =
                Accounts::load(accounts_path(dir.path()), Arc::new(MemoryStore::default()));
            workspace.show_accounts_with(
                accounts,
                Arc::new(FakeGitHub(Mutex::new(Vec::new()))),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let sheet = workspace.read_with(cx, |w, _| w.accounts_sheet().cloned().unwrap());
        sheet.update(cx, |_, cx| cx.emit(AccountsEvent::Dismissed));
        cx.run_until_parked();
        workspace.read_with(cx, |w, _| assert!(w.accounts_sheet().is_none()));
    }
}
