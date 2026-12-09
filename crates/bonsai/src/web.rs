//! Where a repository lives on the web, for Open on GitHub and the like.

use bonsai_git::{Head, Snapshot};
use bonsai_providers::{ProviderKind, WebRepository, hosted_repository};

use crate::accounts::AccountHost;
use gpui_kit::{App, Global};

/// The signed-in accounts' hosts and providers, so a server whose name
/// doesn't say, such as a company's own GitLab or Azure DevOps Server,
/// still links.
#[derive(Clone, Debug, Default)]
pub struct AccountHosts(pub Vec<AccountHost>);

impl Global for AccountHosts {}

/// The site `url` points at, using a signed-in account's provider for its
/// host when there is one.
fn web_for(url: &str, cx: &App) -> Option<WebRepository> {
    let hosts = cx.try_global::<AccountHosts>().map_or(&[][..], |h| &h.0);
    web_with_hosts(url, hosts)
}

fn web_with_hosts(url: &str, hosts: &[AccountHost]) -> Option<WebRepository> {
    let server = |h: &&AccountHost| {
        h.kind == ProviderKind::AzureDevOps && h.host != bonsai_providers::azure::HOST
    };
    // A remote in a connected Azure DevOps Server collection.
    if let Some(web) = hosts
        .iter()
        .filter(server)
        .find_map(|h| WebRepository::azure_server(&h.api_url, url))
    {
        return Some(web);
    }
    // Another remote on such a server's host is not known to be its.
    let kind = hosted_repository(url).and_then(|(host, _)| {
        hosts
            .iter()
            .filter(|h| !server(h))
            .find(|h| h.host == host)
            .map(|h| h.kind)
    });
    WebRepository::from_remote(url, kind)
}

/// The site of `remote`, if its URL points at GitHub, GitLab, Bitbucket, Gitea or Azure DevOps.
#[must_use]
pub fn remote_web(snapshot: &Snapshot, remote: &str, cx: &App) -> Option<WebRepository> {
    let url = snapshot
        .remotes
        .iter()
        .find(|r| r.name == remote)?
        .fetch_url
        .as_deref()?;
    web_for(url, cx)
}

/// The repository's site: `origin`'s, or else the first remote's that is
/// hosted.
#[must_use]
pub fn repository_web(snapshot: &Snapshot, cx: &App) -> Option<WebRepository> {
    let mut remotes: Vec<_> = snapshot.remotes.iter().collect();
    remotes.sort_by_key(|r| r.name != "origin");
    remotes
        .into_iter()
        .find_map(|r| r.fetch_url.as_deref().and_then(|url| web_for(url, cx)))
}

/// What a file link at the work tree points at: the current branch, or the
/// commit when detached.
#[must_use]
pub fn work_tree_revision(snapshot: &Snapshot) -> Option<String> {
    match &snapshot.head {
        Head::Branch { name, oid: Some(_) } => Some(name.clone()),
        Head::Branch { oid: None, .. } => None,
        Head::Detached { oid } => Some(oid.as_str().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signed_in_account_names_a_self_hosted_site() {
        let url = "git@git.example.com:team/engine.git";
        assert_eq!(web_with_hosts(url, &[]), None);
        let hosts = [AccountHost {
            host: "git.example.com".to_owned(),
            kind: ProviderKind::GitLab,
            api_url: "https://git.example.com/api/v4".to_owned(),
        }];
        let web = web_with_hosts(url, &hosts).unwrap();
        assert_eq!(web.open_label(), "Open on GitLab");
        assert_eq!(
            web.commit("abc"),
            "https://git.example.com/team/engine/-/commit/abc"
        );
        // A host that names its site needs no account.
        assert!(web_with_hosts("git@github.com:ada/engine.git", &[]).is_some());
    }

    #[test]
    fn an_azure_devops_server_account_names_its_collections_remotes() {
        let url = "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app";
        assert_eq!(web_with_hosts(url, &[]), None);
        let hosts = [AccountHost {
            host: "tfs.fabrikam.example".to_owned(),
            kind: ProviderKind::AzureDevOps,
            api_url: "https://tfs.fabrikam.example/tfs/DefaultCollection".to_owned(),
        }];
        let home = "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app";
        for url in [
            url,
            "ssh://tfs.fabrikam.example:22/tfs/DefaultCollection/Fiber/_git/app",
            "ssh://tfs.fabrikam.example:22/DefaultCollection/Fiber/_git/app",
        ] {
            let web = web_with_hosts(url, &hosts).unwrap();
            assert_eq!(web.open_label(), "Open on Azure DevOps");
            assert_eq!(web.commit("abc"), format!("{home}/commit/abc"), "{url}");
        }
        // Another collection on the same server is not the account's.
        assert_eq!(
            web_with_hosts(
                "https://tfs.fabrikam.example/tfs/Other/Fiber/_git/app",
                &hosts
            ),
            None
        );
    }
}
