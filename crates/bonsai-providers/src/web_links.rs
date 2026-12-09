//! Links to a repository's pages on its hosting site, for Open on GitHub
//! and the like.

use std::fmt::Write as _;

use crate::{ProviderKind, azure_devops, http::percent_encode, remote_url::hosted_repository};

/// A repository's home on GitHub, GitLab or Bitbucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebRepository {
    pub kind: ProviderKind,
    /// Such as `https://github.com/ada/engine`.
    pub home: String,
}

/// Encodes each segment of `path`, keeping the slashes between them.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}

impl WebRepository {
    /// The site a remote URL points at. `kind` names the provider for a
    /// host whose name doesn't say, such as a company's own GitLab; without
    /// it such hosts are `None`.
    #[must_use]
    pub fn from_remote(url: &str, kind: Option<ProviderKind>) -> Option<Self> {
        let (host, path) = hosted_repository(url)?;
        let kind = kind.or_else(|| {
            if host == azure_devops::HOST {
                Some(ProviderKind::AzureDevOps)
            } else if host.contains("github") {
                Some(ProviderKind::GitHub)
            } else if host.contains("gitlab") {
                Some(ProviderKind::GitLab)
            } else if host.contains("bitbucket") {
                Some(ProviderKind::Bitbucket)
            } else if host.contains("gitea") || host.contains("forgejo") || host == "codeberg.org" {
                Some(ProviderKind::Gitea)
            } else {
                None
            }
        })?;
        Some(Self::hosted(kind, &host, &path))
    }

    /// The site of the repository `full_name` (as
    /// [`hosted_repository`] names it) on `host`.
    #[must_use]
    pub fn hosted(kind: ProviderKind, host: &str, full_name: &str) -> Self {
        let home = match kind {
            ProviderKind::AzureDevOps => azure_devops::web_home(full_name),
            _ => format!("https://{host}/{full_name}"),
        };
        Self { kind, home }
    }

    /// The site of a remote in the Azure DevOps Server collection at
    /// `api_url` (an account's, such as
    /// `https://tfs.example.com/tfs/DefaultCollection`); `None` for a
    /// remote elsewhere, or for Azure DevOps Services, which
    /// [`Self::from_remote`] knows.
    #[must_use]
    pub fn azure_server(api_url: &str, url: &str) -> Option<Self> {
        let instance =
            azure_devops::Instance::parse(api_url).filter(azure_devops::Instance::is_server)?;
        let full_name = instance.repository(url)?;
        Some(Self {
            kind: ProviderKind::AzureDevOps,
            home: instance.web_home(&full_name),
        })
    }

    /// "Open on GitHub" and the like.
    #[must_use]
    pub fn open_label(&self) -> String {
        format!("Open on {}", self.kind.name())
    }

    /// GitLab puts a repository's pages under `/-/`.
    fn pages(&self) -> String {
        match self.kind {
            ProviderKind::GitLab => format!("{}/-", self.home),
            ProviderKind::GitHub
            | ProviderKind::Bitbucket
            | ProviderKind::Gitea
            | ProviderKind::AzureDevOps => self.home.clone(),
        }
    }

    #[must_use]
    pub fn commit(&self, oid: &str) -> String {
        match self.kind {
            ProviderKind::Bitbucket => format!("{}/commits/{oid}", self.home),
            ProviderKind::Gitea | ProviderKind::AzureDevOps => {
                format!("{}/commit/{oid}", self.home)
            }
            ProviderKind::GitHub | ProviderKind::GitLab => format!("{}/commit/{oid}", self.pages()),
        }
    }

    /// A branch's files.
    #[must_use]
    pub fn branch(&self, name: &str) -> String {
        let name = encode_path(name);
        match self.kind {
            ProviderKind::Bitbucket => format!("{}/src/{name}", self.home),
            ProviderKind::Gitea => format!("{}/src/branch/{name}", self.home),
            ProviderKind::AzureDevOps => format!("{}?version=GB{name}", self.home),
            ProviderKind::GitHub | ProviderKind::GitLab => format!("{}/tree/{name}", self.pages()),
        }
    }

    /// A file at `revision`, scrolled to `line` when given.
    #[must_use]
    pub fn file(&self, revision: &str, path: &str, line: Option<u32>) -> String {
        self.file_lines(revision, path, line.map(|n| (n, n)))
    }

    /// A file at `revision` with lines `first` to `last` marked, as
    /// "Copy Link to Lines" shares them. One line when they're the same.
    #[must_use]
    pub fn file_lines(&self, revision: &str, path: &str, lines: Option<(u32, u32)>) -> String {
        if self.kind == ProviderKind::AzureDevOps {
            return self.azure_file(revision, path, lines);
        }
        let path = encode_path(path);
        let revision = encode_path(revision);
        let anchor = lines.map_or_else(String::new, |(first, last)| {
            let (first, last) = (first.min(last), first.max(last));
            match (self.kind, first == last) {
                (ProviderKind::Bitbucket, true) => format!("#lines-{first}"),
                (ProviderKind::Bitbucket, false) => format!("#lines-{first}:{last}"),
                (_, true) => format!("#L{first}"),
                (ProviderKind::GitLab, false) => format!("#L{first}-{last}"),
                (ProviderKind::GitHub | ProviderKind::Gitea | ProviderKind::AzureDevOps, false) => {
                    format!("#L{first}-L{last}")
                }
            }
        });
        match self.kind {
            ProviderKind::Bitbucket => format!("{}/src/{revision}/{path}{anchor}", self.home),
            ProviderKind::Gitea => {
                // Gitea's file pages name the kind of revision: a full
                // commit hash, or else a branch.
                let kind =
                    if revision.len() == 40 && revision.chars().all(|c| c.is_ascii_hexdigit()) {
                        "commit"
                    } else {
                        "branch"
                    };
                format!("{}/src/{kind}/{revision}/{path}{anchor}", self.home)
            }
            ProviderKind::GitHub | ProviderKind::GitLab | ProviderKind::AzureDevOps => {
                format!("{}/blob/{revision}/{path}{anchor}", self.pages())
            }
        }
    }

    /// Azure DevOps names the file, revision and lines in the query: `GC`
    /// before a commit, `GB` before a branch.
    fn azure_file(&self, revision: &str, path: &str, lines: Option<(u32, u32)>) -> String {
        let version = if revision.len() == 40 && revision.chars().all(|c| c.is_ascii_hexdigit()) {
            "GC"
        } else {
            "GB"
        };
        let mut url = format!(
            "{}?path=/{}&version={version}{}",
            self.home,
            encode_path(path),
            encode_path(revision)
        );
        if let Some((first, last)) = lines {
            let (first, last) = (first.min(last), first.max(last));
            let _ = write!(
                url,
                "&line={first}&lineEnd={last}&lineStartColumn=1&lineStyle=plain&_a=contents"
            );
        }
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_to_github_pages() {
        let web = WebRepository::from_remote("git@github.com:ada/engine.git", None).unwrap();
        assert_eq!(web.open_label(), "Open on GitHub");
        assert_eq!(
            web.commit("abc"),
            "https://github.com/ada/engine/commit/abc"
        );
        assert_eq!(
            web.branch("feature/new tabs"),
            "https://github.com/ada/engine/tree/feature/new%20tabs"
        );
        assert_eq!(
            web.file("abc", "src/main.rs", Some(12)),
            "https://github.com/ada/engine/blob/abc/src/main.rs#L12"
        );
    }

    #[test]
    fn links_to_gitea_pages() {
        let web = WebRepository::from_remote("https://codeberg.org/ada/engine.git", None).unwrap();
        assert_eq!(web.open_label(), "Open on Gitea");
        assert_eq!(
            web.commit("abc"),
            "https://codeberg.org/ada/engine/commit/abc"
        );
        assert_eq!(
            web.branch("main"),
            "https://codeberg.org/ada/engine/src/branch/main"
        );
        let full = "a".repeat(40);
        assert_eq!(
            web.file(&full, "a.rs", Some(3)),
            format!("https://codeberg.org/ada/engine/src/commit/{full}/a.rs#L3")
        );
        assert_eq!(
            web.file("main", "a.rs", None),
            "https://codeberg.org/ada/engine/src/branch/main/a.rs"
        );
    }

    #[test]
    fn links_to_gitlab_and_bitbucket_pages() {
        let lab =
            WebRepository::from_remote("https://gitlab.com/team/sub/engine.git", None).unwrap();
        assert_eq!(
            lab.commit("abc"),
            "https://gitlab.com/team/sub/engine/-/commit/abc"
        );
        assert_eq!(
            lab.file("main", "a.rs", None),
            "https://gitlab.com/team/sub/engine/-/blob/main/a.rs"
        );
        let bit = WebRepository::from_remote("git@bitbucket.org:ada/engine.git", None).unwrap();
        assert_eq!(
            bit.commit("abc"),
            "https://bitbucket.org/ada/engine/commits/abc"
        );
        assert_eq!(
            bit.branch("main"),
            "https://bitbucket.org/ada/engine/src/main"
        );
        assert_eq!(
            bit.file("abc", "a.rs", Some(3)),
            "https://bitbucket.org/ada/engine/src/abc/a.rs#lines-3"
        );
    }

    #[test]
    fn links_to_azure_devops_pages() {
        let web =
            WebRepository::from_remote("git@ssh.dev.azure.com:v3/fabrikam/Fiber%20Cloud/app", None)
                .unwrap();
        assert_eq!(web.open_label(), "Open on Azure DevOps");
        let home = "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app";
        assert_eq!(web.home, home);
        assert_eq!(web.commit("abc"), format!("{home}/commit/abc"));
        assert_eq!(
            web.branch("feature/tabs"),
            format!("{home}?version=GBfeature/tabs")
        );
        assert_eq!(
            web.file("main", "src/a b.rs", None),
            format!("{home}?path=/src/a%20b.rs&version=GBmain")
        );
        let full = "a".repeat(40);
        assert_eq!(
            web.file_lines(&full, "a.rs", Some((7, 3))),
            format!(
                "{home}?path=/a.rs&version=GC{full}&line=3&lineEnd=7&lineStartColumn=1&lineStyle=plain&_a=contents"
            )
        );
    }

    #[test]
    fn needs_a_kind_for_an_unknown_host() {
        let url = "git@git.example.com:team/engine.git";
        assert_eq!(WebRepository::from_remote(url, None), None);
        let web = WebRepository::from_remote(url, Some(ProviderKind::GitLab)).unwrap();
        assert_eq!(
            web.branch("main"),
            "https://git.example.com/team/engine/-/tree/main"
        );
        assert_eq!(WebRepository::from_remote("/tmp/local", None), None);
    }

    #[test]
    fn marks_a_run_of_lines_the_way_each_site_reads_it() {
        let lines = Some((3, 7));
        let hub = WebRepository::from_remote("git@github.com:ada/engine.git", None).unwrap();
        assert_eq!(
            hub.file_lines("abc", "a.rs", lines),
            "https://github.com/ada/engine/blob/abc/a.rs#L3-L7"
        );
        let lab = WebRepository::from_remote("git@gitlab.com:ada/engine.git", None).unwrap();
        assert_eq!(
            lab.file_lines("abc", "a.rs", Some((7, 3))),
            "https://gitlab.com/ada/engine/-/blob/abc/a.rs#L3-7"
        );
        let bit = WebRepository::from_remote("git@bitbucket.org:ada/engine.git", None).unwrap();
        assert_eq!(
            bit.file_lines("abc", "a.rs", lines),
            "https://bitbucket.org/ada/engine/src/abc/a.rs#lines-3:7"
        );
        let tea = WebRepository::from_remote("https://codeberg.org/ada/engine", None).unwrap();
        assert_eq!(
            tea.file_lines("main", "a.rs", Some((4, 4))),
            "https://codeberg.org/ada/engine/src/branch/main/a.rs#L4"
        );
    }
}
