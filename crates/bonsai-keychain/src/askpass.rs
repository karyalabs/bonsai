//! Answering Git's credential prompts for connected accounts.

use std::fmt::Write as _;

use crate::{Prompt, PromptKind, Secret, TokenKey, TokenStore};

/// The environment variable that tells the askpass process which accounts
/// are connected. It holds host and user names only, never a token.
pub const ACCOUNTS_ENV: &str = "BONSAI_ASKPASS_ACCOUNTS";

/// A connected account askpass may answer for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRef {
    /// Host, lowercase, with a port when not the default.
    pub host: String,
    /// The account's name, which keys its token.
    pub account: String,
    /// The user name Git sends with the token: `x-access-token` for GitHub,
    /// `oauth2` for GitLab, the account name for Bitbucket.
    pub git_username: String,
}

/// `host user git-user` per line, each field percent-encoded.
#[must_use]
pub fn encode_accounts(accounts: &[AccountRef]) -> String {
    accounts
        .iter()
        .map(|a| {
            [&a.host, &a.account, &a.git_username]
                .map(|f| encode(f))
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn decode_accounts(text: &str) -> Vec<AccountRef> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ').map(decode);
            Some(AccountRef {
                host: fields.next()??.to_ascii_lowercase(),
                account: fields.next()??,
                git_username: fields.next()??,
            })
        })
        .collect()
}

fn encode(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    for byte in field.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~:@".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn decode(field: &str) -> Option<String> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(field.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().filter(|s| !s.is_empty())
}

/// What to print for `prompt`, or `None` to decline so Git falls back to
/// the user's own credential setup. Only HTTPS prompts are answered (plain
/// HTTP only on loopback, for local servers), and a password only goes to
/// the host its account belongs to.
#[must_use]
pub fn answer(prompt: &str, accounts: &[AccountRef], store: &dyn TokenStore) -> Option<Secret> {
    let prompt = Prompt::parse(prompt)?;
    if prompt.scheme != "https" && !is_loopback(&prompt.host) {
        return None;
    }
    // An older Azure DevOps remote, `{org}.visualstudio.com`, belongs to
    // the account on dev.azure.com for that organization, and to no other.
    let legacy_org = azure_legacy_organization(&prompt.host);
    let serves = |a: &AccountRef| match legacy_org {
        Some(org) => a.host == AZURE_HOST && a.git_username.eq_ignore_ascii_case(org),
        None => a.host == prompt.host,
    };
    // When Git already chose a user, answer only for the matching account.
    // Without one, two accounts on the host leave Git's intent unclear.
    let account = if let Some(user) = &prompt.username {
        accounts
            .iter()
            .find(|a| serves(a) && (a.git_username == *user || a.account == *user))?
    } else {
        let mut candidates = accounts.iter().filter(|a| serves(a));
        let first = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        first
    };
    match prompt.kind {
        PromptKind::Username => Some(Secret::new(account.git_username.clone())),
        PromptKind::Password => store
            .get(&TokenKey::new(&account.host, &account.account))
            .ok()
            .flatten(),
    }
}

/// Azure DevOps' host, where its accounts live.
const AZURE_HOST: &str = "dev.azure.com";

/// `fabrikam` for `fabrikam.visualstudio.com`, the address Azure DevOps
/// organizations had before dev.azure.com: exactly one label of letters,
/// digits and hyphens before it, and no port.
fn azure_legacy_organization(host: &str) -> Option<&str> {
    let org = host.strip_suffix(".visualstudio.com")?;
    (!org.is_empty() && org.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then_some(org)
}

/// `localhost`, `127.x.x.x` or `[::1]`, with or without a port.
fn is_loopback(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        host.rsplit_once(':').map_or(host, |(name, _)| name)
    };
    name == "localhost"
        || name == "::1"
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryStore;

    fn accounts() -> Vec<AccountRef> {
        vec![
            AccountRef {
                host: "github.com".into(),
                account: "ada".into(),
                git_username: "x-access-token".into(),
            },
            AccountRef {
                host: "gitlab.example.com:8443".into(),
                account: "ada lovelace".into(),
                git_username: "oauth2".into(),
            },
        ]
    }

    #[test]
    fn accounts_survive_the_environment() {
        let encoded = encode_accounts(&accounts());
        assert!(!encoded.contains("ada lovelace"));
        assert_eq!(decode_accounts(&encoded), accounts());
        assert_eq!(decode_accounts("broken line\n\n"), []);
    }

    #[test]
    fn answers_only_for_connected_hosts() {
        let store = MemoryStore::default();
        store
            .set(&TokenKey::new("github.com", "ada"), &Secret::new("ghp_1"))
            .unwrap();
        let accounts = accounts();
        let ask = |prompt: &str| answer(prompt, &accounts, &store).map(|s| s.expose().to_owned());
        assert_eq!(
            ask("Username for 'https://github.com': ").as_deref(),
            Some("x-access-token")
        );
        assert_eq!(
            ask("Password for 'https://x-access-token@github.com': ").as_deref(),
            Some("ghp_1")
        );
        // Another host, another user, plain HTTP, or no stored token: decline.
        assert_eq!(
            ask("Password for 'https://x-access-token@evil.example': "),
            None
        );
        assert_eq!(ask("Password for 'https://someone@github.com': "), None);
        assert_eq!(
            ask("Password for 'http://x-access-token@github.com': "),
            None
        );
        assert_eq!(
            ask("Password for 'https://oauth2@gitlab.example.com:8443': "),
            None
        );
        assert!(
            is_loopback("127.0.0.1:8080") && is_loopback("[::1]:9") && is_loopback("localhost")
        );
        assert!(!is_loopback("github.com") && !is_loopback("10.0.0.1:80"));
        assert_eq!(ask("Enter passphrase for key 'id_ed25519': "), None);
    }

    #[test]
    fn answers_an_azure_organization_at_its_older_address() {
        let accounts = vec![
            AccountRef {
                host: "dev.azure.com".into(),
                account: "fabrikam/ada@fabrikam.com".into(),
                git_username: "fabrikam".into(),
            },
            // Not Azure DevOps, though its user name is the same.
            AccountRef {
                host: "github.com".into(),
                account: "contoso".into(),
                git_username: "contoso".into(),
            },
        ];
        let store = MemoryStore::default();
        store
            .set(
                &TokenKey::new("dev.azure.com", "fabrikam/ada@fabrikam.com"),
                &Secret::new("pat-f"),
            )
            .unwrap();
        store
            .set(&TokenKey::new("github.com", "contoso"), &Secret::new("ghp"))
            .unwrap();
        let ask = |prompt: &str| answer(prompt, &accounts, &store).map(|s| s.expose().to_owned());
        for prompt in [
            "Password for 'https://fabrikam.visualstudio.com': ",
            "Password for 'https://Fabrikam.VisualStudio.com': ",
            "Password for 'https://fabrikam@fabrikam.visualstudio.com': ",
        ] {
            assert_eq!(ask(prompt).as_deref(), Some("pat-f"), "{prompt}");
        }
        assert_eq!(
            ask("Username for 'https://fabrikam.visualstudio.com': ").as_deref(),
            Some("fabrikam")
        );
        // Another organization, a lookalike host, a port, plain HTTP, or a
        // user that isn't this account's: decline.
        for prompt in [
            "Password for 'https://contoso.visualstudio.com': ",
            "Password for 'https://evil.fabrikam.visualstudio.com': ",
            "Password for 'https://fabrikam.visualstudio.com.evil.example': ",
            "Password for 'https://fabrikam.visualstudio.com:8443': ",
            "Password for 'https://.visualstudio.com': ",
            "Password for 'https://fabrikam.visualstudio.com.': ",
            "Password for 'https://fabrikam.visualstudio.com@evil.example': ",
            "Password for 'https://fabrikam@evil.example/fabrikam.visualstudio.com': ",
            "Password for 'https://fabrikam.visualstudio.com%2eevil.example': ",
            "Password for 'https://fabr\u{0131}kam.visualstudio.com': ",
            "Password for 'https://xn--fabrkam-q4a.visualstudio.com': ",
            "Password for 'https://fabrikam.visualstudio.co': ",
            "Password for 'https://fabrikamvisualstudio.com': ",
            "Password for 'http://fabrikam.visualstudio.com': ",
            "Password for 'https://contoso@fabrikam.visualstudio.com': ",
        ] {
            assert_eq!(ask(prompt), None, "{prompt}");
        }
    }

    #[test]
    fn answers_an_azure_devops_server_only_at_its_host_and_port() {
        // Two collections on one server, on a port of its own.
        let accounts = vec![
            AccountRef {
                host: "devops.fabrikam.example:8443".into(),
                account: "DefaultCollection/FABRIKAM\\ada".into(),
                git_username: "DefaultCollection".into(),
            },
            AccountRef {
                host: "devops.fabrikam.example:8443".into(),
                account: "Research/FABRIKAM\\ada".into(),
                git_username: "Research".into(),
            },
        ];
        let store = MemoryStore::default();
        for (account, token) in [
            ("DefaultCollection/FABRIKAM\\ada", "pat-d"),
            ("Research/FABRIKAM\\ada", "pat-r"),
        ] {
            store
                .set(
                    &TokenKey::new("devops.fabrikam.example:8443", account),
                    &Secret::new(token),
                )
                .unwrap();
        }
        let ask = |prompt: &str| answer(prompt, &accounts, &store).map(|s| s.expose().to_owned());
        assert_eq!(
            ask("Password for 'https://Research@devops.fabrikam.example:8443': ").as_deref(),
            Some("pat-r")
        );
        assert_eq!(
            ask("Password for 'https://DefaultCollection@devops.fabrikam.example:8443': ")
                .as_deref(),
            Some("pat-d")
        );
        // Without a user, two collections leave it unclear; another port,
        // the bare host, a lookalike or plain HTTP get nothing.
        for prompt in [
            "Username for 'https://devops.fabrikam.example:8443': ",
            "Password for 'https://Research@devops.fabrikam.example': ",
            "Password for 'https://Research@devops.fabrikam.example:443': ",
            "Password for 'https://Research@devops.fabrikam.example:8080': ",
            "Password for 'https://Research@devops.fabrikam.example.evil.example:8443': ",
            "Password for 'http://Research@devops.fabrikam.example:8443': ",
        ] {
            assert_eq!(ask(prompt), None, "{prompt}");
        }
    }

    #[test]
    fn two_accounts_on_one_host_need_the_user_in_the_url() {
        let mut accounts = accounts();
        accounts.push(AccountRef {
            host: "github.com".into(),
            account: "work".into(),
            git_username: "work".into(),
        });
        let store = MemoryStore::default();
        store
            .set(
                &TokenKey::new("github.com", "work"),
                &Secret::new("ghp_work"),
            )
            .unwrap();
        assert_eq!(
            answer("Username for 'https://github.com': ", &accounts, &store),
            None
        );
        assert_eq!(
            answer(
                "Password for 'https://work@github.com': ",
                &accounts,
                &store
            )
            .map(|s| s.expose().to_owned())
            .as_deref(),
            Some("ghp_work")
        );
    }
}
