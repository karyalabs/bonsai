//! Connected accounts (CONTEXT.md: Account): who is signed in where. The
//! list (no secrets) lives in `accounts.json` beside the session; tokens
//! live in the Keychain under (host, username). Askpass reads the same
//! list, so a new sign-in reaches Git at once.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use bonsai_keychain::{AccountRef, Secret, TokenKey, TokenStore};
use bonsai_providers::{
    Account, AzureDevOps, Bitbucket, BitbucketCredential, GitHub, GitLab, Gitea, HttpClient,
    Provider, ProviderKind,
};
use serde::{Deserialize, Serialize};

/// How the account signed in, which decides what Git and the API send.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInMethod {
    /// A personal access token, or a GitHub device-flow token.
    #[default]
    Token,
    /// An OAuth access token (GitLab, Bitbucket).
    OAuth,
    /// A Bitbucket API token, which the API pairs with the account's email.
    ApiToken { email: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connected {
    pub account: Account,
    #[serde(default)]
    pub method: SignInMethod,
}

impl Connected {
    /// The user name Git sends with the token over HTTPS.
    #[must_use]
    pub fn git_username(&self) -> String {
        match (self.account.kind, &self.method) {
            (ProviderKind::GitHub, _) => "x-access-token".to_owned(),
            (ProviderKind::GitLab, _) => "oauth2".to_owned(),
            (ProviderKind::Bitbucket, SignInMethod::OAuth) => "x-token-auth".to_owned(),
            (ProviderKind::Bitbucket | ProviderKind::Gitea, _) => self.account.username.clone(),
            // The organization, as Azure DevOps clone URLs carry it.
            (ProviderKind::AzureDevOps, _) => {
                bonsai_providers::azure::collection(&self.account.api_url)
                    .unwrap_or_else(|| self.account.username.clone())
            }
        }
    }

    #[must_use]
    pub fn key(&self) -> TokenKey {
        // Azure DevOps organizations share a host, and a person signs in to
        // each with the same address, so the organization tells them apart.
        let account = match (
            self.account.kind,
            bonsai_providers::azure::collection(&self.account.api_url),
        ) {
            (ProviderKind::AzureDevOps, Some(org)) => {
                format!("{org}/{}", self.account.username)
            }
            _ => self.account.username.clone(),
        };
        TokenKey::new(&self.account.host, account)
    }

    /// The credential string the provider's API calls take.
    #[must_use]
    pub fn api_token(&self, token: &Secret) -> String {
        match &self.method {
            SignInMethod::ApiToken { email } => BitbucketCredential::ApiToken {
                email: email.clone(),
                token: token.expose().to_owned(),
            }
            .encode(),
            _ => token.expose().to_owned(),
        }
    }
}

/// The provider for a host.
pub fn provider<C: HttpClient + 'static>(
    kind: ProviderKind,
    host: &str,
    client: C,
) -> Box<dyn Provider> {
    match kind {
        ProviderKind::GitHub if host == "github.com" => Box::new(GitHub::new(client)),
        ProviderKind::GitHub => Box::new(GitHub::enterprise(client, host)),
        ProviderKind::GitLab => Box::new(GitLab::self_managed(client, host)),
        ProviderKind::Bitbucket => Box::new(Bitbucket::new(client)),
        ProviderKind::Gitea => Box::new(Gitea::new(client, host)),
        ProviderKind::AzureDevOps => Box::new(AzureDevOps::new(client, host)),
    }
}

/// The provider for a connected account. Azure DevOps lists the
/// repositories of the organization the account signed in with.
pub fn account_provider<C: HttpClient + 'static>(
    account: &Account,
    client: C,
) -> Box<dyn Provider> {
    provider(account.kind, &provider_host(account), client)
}

/// What [`provider`] takes as the host for an account: the web host, or
/// for Azure DevOps `dev.azure.com/{organization}`.
#[must_use]
pub fn provider_host(account: &Account) -> String {
    match account.kind {
        ProviderKind::AzureDevOps => account
            .api_url
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .to_owned(),
        _ => account.host.clone(),
    }
}

/// Whether repositories on `kind` have an issue tracker, for showing New
/// Issue before any account or request is involved.
#[must_use]
pub fn has_issues(kind: ProviderKind) -> bool {
    /// Answers nothing: the provider is only asked what it can do.
    struct Offline;
    impl HttpClient for Offline {
        fn send(
            &self,
            _: bonsai_providers::Request,
        ) -> bonsai_providers::BoxFuture<'_, Result<bonsai_providers::Response, String>> {
            Box::pin(async { Err("offline".to_owned()) })
        }
    }
    provider(kind, default_host(kind), Offline).has_issues()
}

/// The default host for each provider.
#[must_use]
pub fn default_host(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::GitHub => "github.com",
        ProviderKind::GitLab => "gitlab.com",
        ProviderKind::Bitbucket => "bitbucket.org",
        ProviderKind::Gitea => "codeberg.org",
        // The organization goes after it.
        ProviderKind::AzureDevOps => "dev.azure.com/",
    }
}

#[must_use]
pub fn accounts_path(data_dir: &Path) -> PathBuf {
    data_dir.join("accounts.json")
}

pub struct Accounts {
    path: PathBuf,
    list: Vec<Connected>,
    store: Arc<dyn TokenStore>,
}

impl Accounts {
    /// Reads the list; a missing or unreadable file is no accounts.
    pub fn load(path: PathBuf, store: Arc<dyn TokenStore>) -> Self {
        let list = read(&path);
        Self { path, list, store }
    }

    #[must_use]
    pub fn list(&self) -> &[Connected] {
        &self.list
    }

    #[must_use]
    pub fn store(&self) -> &Arc<dyn TokenStore> {
        &self.store
    }

    /// The account's token from the Keychain, if it is still there.
    #[must_use]
    pub fn token(&self, connected: &Connected) -> Option<Secret> {
        self.store.get(&connected.key()).ok().flatten()
    }

    /// Adds or replaces an account and stores its token.
    pub fn add(&mut self, connected: Connected, token: &Secret) -> Result<(), String> {
        self.store
            .set(&connected.key(), token)
            .map_err(|e| e.to_string())?;
        self.list.retain(|c| c.key() != connected.key());
        self.list.push(connected);
        self.list.sort_by(|a, b| {
            (a.account.kind.name(), &a.account.host, &a.account.username).cmp(&(
                b.account.kind.name(),
                &b.account.host,
                &b.account.username,
            ))
        });
        self.save()
    }

    /// Signs out: forgets the account and deletes its token.
    pub fn remove(&mut self, key: &TokenKey) -> Result<(), String> {
        self.store.delete(key).map_err(|e| e.to_string())?;
        self.list.retain(|c| c.key() != *key);
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let temp = self.path.with_extension("json.tmp");
            std::fs::write(&temp, serde_json::to_vec_pretty(&self.list)?)?;
            std::fs::rename(temp, &self.path)
        };
        write().map_err(|e| format!("Bonsai could not save the accounts list: {e}"))
    }
}

fn read(path: &Path) -> Vec<Connected> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// A signed-in account's web host, provider and API URL, for links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountHost {
    /// Lowercase.
    pub host: String,
    pub kind: ProviderKind,
    /// An Azure DevOps Server account's collection URL, say.
    pub api_url: String,
}

/// Each signed-in account's web host and provider, from the accounts file,
/// so links to a self-hosted server know which site it is.
#[must_use]
pub fn account_hosts(path: &Path) -> Vec<AccountHost> {
    read(path)
        .into_iter()
        .map(|c| AccountHost {
            host: c.account.host.to_ascii_lowercase(),
            kind: c.account.kind,
            api_url: c.account.api_url,
        })
        .collect()
}

/// What askpass may answer for, from the accounts file.
#[must_use]
pub fn askpass_accounts(path: &Path) -> Vec<AccountRef> {
    read(path)
        .into_iter()
        .map(|c| {
            // The Keychain entry askpass reads is the account's key.
            let key = c.key();
            AccountRef {
                git_username: c.git_username(),
                host: c.account.host,
                account: key.account,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use bonsai_keychain::MemoryStore;

    use super::*;

    fn connected(kind: ProviderKind, host: &str, user: &str, method: SignInMethod) -> Connected {
        Connected {
            account: Account {
                kind,
                host: host.into(),
                api_url: String::new(),
                username: user.into(),
                display_name: None,
                avatar_url: None,
            },
            method,
        }
    }

    #[test]
    fn adds_replaces_and_signs_out_keeping_tokens_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = accounts_path(dir.path());
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(path.clone(), store.clone());
        let github = connected(
            ProviderKind::GitHub,
            "github.com",
            "ada",
            SignInMethod::Token,
        );
        let bitbucket = connected(
            ProviderKind::Bitbucket,
            "bitbucket.org",
            "ada",
            SignInMethod::ApiToken {
                email: "ada@example.com".into(),
            },
        );
        accounts
            .add(github.clone(), &Secret::new("ghp_one"))
            .unwrap();
        accounts
            .add(bitbucket.clone(), &Secret::new("ATATT"))
            .unwrap();
        accounts
            .add(github.clone(), &Secret::new("ghp_two"))
            .unwrap();

        let reloaded = Accounts::load(path.clone(), store.clone());
        assert_eq!(reloaded.list().len(), 2);
        assert_eq!(reloaded.token(&github).unwrap().expose(), "ghp_two");
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(!file.contains("ghp_") && !file.contains("ATATT"));

        assert_eq!(
            bitbucket.api_token(&Secret::new("ATATT")),
            "ada@example.com:ATATT"
        );
        let refs = askpass_accounts(&path);
        assert_eq!(
            refs[0].git_username, "ada",
            "Bitbucket API tokens use the username"
        );
        assert_eq!(refs[1].git_username, "x-access-token");

        accounts.remove(&github.key()).unwrap();
        assert_eq!(accounts.token(&github), None);
        assert_eq!(Accounts::load(path, store).list(), [bitbucket]);
    }

    #[test]
    fn azure_devops_accounts_carry_their_organization() {
        let mut azure = connected(
            ProviderKind::AzureDevOps,
            "dev.azure.com",
            "ada@fabrikam.com",
            SignInMethod::Token,
        );
        azure.account.api_url = "https://dev.azure.com/fabrikam".into();
        // Clone URLs read `https://fabrikam@dev.azure.com/...`, so askpass
        // answers for the organization's name.
        assert_eq!(azure.git_username(), "fabrikam");
        assert_eq!(provider_host(&azure.account), "dev.azure.com/fabrikam");
        // The Keychain entry earlier releases saved the token under.
        assert_eq!(
            azure.key(),
            TokenKey::new("dev.azure.com", "fabrikam/ada@fabrikam.com")
        );
        // The same person in another organization is another account, with
        // its own token.
        let mut other = azure.clone();
        other.account.api_url = "https://dev.azure.com/contoso".into();
        assert_ne!(azure.key(), other.key());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(path.clone(), store);
        accounts.add(azure.clone(), &Secret::new("pat-f")).unwrap();
        accounts.add(other.clone(), &Secret::new("pat-c")).unwrap();
        assert_eq!(accounts.list().len(), 2);
        assert_eq!(accounts.token(&azure).unwrap().expose(), "pat-f");
        let refs = askpass_accounts(&path);
        let answer = bonsai_keychain::answer(
            "Password for 'https://contoso@dev.azure.com': ",
            &refs,
            accounts.store().as_ref(),
        );
        assert_eq!(answer.unwrap().expose(), "pat-c");
        // An older `{org}.visualstudio.com` remote gets its organization's
        // token, and only its.
        let legacy = bonsai_keychain::answer(
            "Password for 'https://fabrikam.visualstudio.com': ",
            &refs,
            accounts.store().as_ref(),
        );
        assert_eq!(legacy.unwrap().expose(), "pat-f");
        assert!(
            bonsai_keychain::answer(
                "Password for 'https://northwind.visualstudio.com': ",
                &refs,
                accounts.store().as_ref(),
            )
            .is_none()
        );
        assert_eq!(
            account_provider(&azure.account, crate::http::default_client()).kind(),
            ProviderKind::AzureDevOps
        );
        let github = connected(
            ProviderKind::GitHub,
            "github.com",
            "ada",
            SignInMethod::Token,
        );
        assert_eq!(provider_host(&github.account), "github.com");
    }

    #[test]
    fn azure_devops_server_accounts_answer_only_their_server() {
        let mut server = connected(
            ProviderKind::AzureDevOps,
            "tfs.fabrikam.example",
            "FABRIKAM\\ada",
            SignInMethod::Token,
        );
        server.account.api_url = "https://tfs.fabrikam.example/tfs/DefaultCollection".into();
        assert_eq!(server.git_username(), "DefaultCollection");
        assert_eq!(
            provider_host(&server.account),
            "tfs.fabrikam.example/tfs/DefaultCollection"
        );
        assert_eq!(
            server.key(),
            TokenKey::new("tfs.fabrikam.example", "DefaultCollection/FABRIKAM\\ada")
        );
        let mut cloud = connected(
            ProviderKind::AzureDevOps,
            "dev.azure.com",
            "ada@fabrikam.com",
            SignInMethod::Token,
        );
        cloud.account.api_url = "https://dev.azure.com/fabrikam".into();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(path.clone(), store.clone());
        accounts.add(server.clone(), &Secret::new("pat-s")).unwrap();
        accounts.add(cloud.clone(), &Secret::new("pat-c")).unwrap();
        let reloaded = Accounts::load(path.clone(), store);
        assert_eq!(reloaded.list().len(), 2);
        assert_eq!(reloaded.token(&server).unwrap().expose(), "pat-s");
        let hosts = account_hosts(&path);
        assert!(hosts.iter().any(|h| h.host == "tfs.fabrikam.example"
            && h.api_url == "https://tfs.fabrikam.example/tfs/DefaultCollection"));

        let refs = askpass_accounts(&path);
        let ask = |prompt: &str| {
            bonsai_keychain::answer(prompt, &refs, reloaded.store().as_ref())
                .map(|s| s.expose().to_owned())
        };
        assert_eq!(
            ask("Username for 'https://tfs.fabrikam.example': ").as_deref(),
            Some("DefaultCollection")
        );
        assert_eq!(
            ask("Password for 'https://DefaultCollection@tfs.fabrikam.example': ").as_deref(),
            Some("pat-s")
        );
        // Not another port, host, scheme or user; and the cloud's token
        // never goes to the server.
        for prompt in [
            "Password for 'https://DefaultCollection@tfs.fabrikam.example:8443': ",
            "Password for 'https://DefaultCollection@tfs.fabrikam.example.evil.example': ",
            "Password for 'https://DefaultCollection@evil.example': ",
            "Password for 'http://DefaultCollection@tfs.fabrikam.example': ",
            "Password for 'https://fabrikam@tfs.fabrikam.example': ",
        ] {
            assert_eq!(ask(prompt), None, "{prompt}");
        }
        assert_eq!(
            ask("Password for 'https://fabrikam@dev.azure.com': ").as_deref(),
            Some("pat-c")
        );
        assert_eq!(
            account_provider(&server.account, crate::http::default_client()).kind(),
            ProviderKind::AzureDevOps
        );
    }

    #[test]
    fn bitbucket_has_no_issue_tracker() {
        assert!(!has_issues(ProviderKind::Bitbucket));
        assert!(has_issues(ProviderKind::GitHub));
        assert!(has_issues(ProviderKind::GitLab));
        assert!(has_issues(ProviderKind::Gitea));
    }
}
