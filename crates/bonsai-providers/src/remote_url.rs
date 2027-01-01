//! Which hosted repository a Git remote URL points at.

/// The host and `owner/name` (the full namespace path on GitLab) of a
/// remote URL in any of Git's forms: `https://host/owner/name.git`,
/// `git@host:owner/name.git` or `ssh://git@host:22/owner/name`.
///
/// Azure DevOps remotes, in any of their forms, are `dev.azure.com` and
/// `organization/project/repository`.
#[must_use]
pub fn hosted_repository(url: &str) -> Option<(String, String)> {
    let (host, path) = host_and_path(url)?;
    let host = host.split(':').next()?.to_owned();
    if let Some(found) = azure_repository(&host, &path) {
        return Some(found);
    }
    // GitLab serves the same repository under `/-/`-free paths only.
    (!host.is_empty() && path.contains('/') && !path.contains("/-/")).then_some((host, path))
}

/// The host (lowercase, with the URL's port, if any) and the path (without
/// slashes around it or `.git` after it) of a remote URL in any of Git's
/// forms.
pub(crate) fn host_and_path(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme == "file" {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        (
            authority.rsplit_once('@').map_or(authority, |(_, h)| h),
            path,
        )
    } else {
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') || authority.is_empty() {
            return None;
        }
        (
            authority.rsplit_once('@').map_or(authority, |(_, h)| h),
            path,
        )
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    Some((host.to_ascii_lowercase(), path.to_owned()))
}

/// An Azure DevOps remote: `dev.azure.com/{org}/{project}/_git/{repo}`,
/// `ssh.dev.azure.com:v3/{org}/{project}/{repo}`, or the older
/// `{org}.visualstudio.com/{project}/_git/{repo}` and
/// `vs-ssh.visualstudio.com:v3/{org}/{project}/{repo}`.
fn azure_repository(host: &str, path: &str) -> Option<(String, String)> {
    let segments: Vec<String> = path.split('/').map(decode).collect::<Option<_>>()?;
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let (org, project, repo) = match (host, segments.as_slice()) {
        ("ssh.dev.azure.com" | "vs-ssh.visualstudio.com", ["v3", org, project, repo]) => {
            (*org, *project, *repo)
        }
        ("dev.azure.com", [org, project, "_git", repo]) => (*org, *project, *repo),
        // A project's default repository can leave the project out.
        ("dev.azure.com", [org, "_git", repo]) => (*org, *repo, *repo),
        (host, rest) => {
            let org = host.strip_suffix(".visualstudio.com")?;
            // Azure DevOps doesn't mind the case of its URLs.
            let rest = match rest {
                [first, rest @ ..] if first.eq_ignore_ascii_case("DefaultCollection") => rest,
                rest => rest,
            };
            match rest {
                [project, "_git", repo] => (org, *project, *repo),
                ["_git", repo] => (org, *repo, *repo),
                _ => return None,
            }
        }
    };
    (![org, project, repo].iter().any(|s| s.is_empty())).then(|| {
        (
            "dev.azure.com".to_owned(),
            format!("{org}/{project}/{repo}"),
        )
    })
}

/// Undoes percent-encoding, as in `My%20Project`.
pub(crate) fn decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(segment.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::hosted_repository;

    #[test]
    fn reads_every_url_form() {
        let expect = |url: &str, host: &str, path: &str| {
            assert_eq!(
                hosted_repository(url),
                Some((host.to_owned(), path.to_owned())),
                "{url}"
            );
        };
        expect(
            "https://github.com/Ada/Engine.git",
            "github.com",
            "Ada/Engine",
        );
        expect("git@github.com:ada/engine.git", "github.com", "ada/engine");
        expect(
            "ssh://git@gitlab.example.com:2222/team/sub/engine",
            "gitlab.example.com",
            "team/sub/engine",
        );
        expect(
            "https://ada@bitbucket.org/analytical/engine.git",
            "bitbucket.org",
            "analytical/engine",
        );
        for url in [
            "https://fabrikam@dev.azure.com/fabrikam/Fiber%20Cloud/_git/app",
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app",
            "git@ssh.dev.azure.com:v3/fabrikam/Fiber%20Cloud/app",
            "https://fabrikam.visualstudio.com/Fiber%20Cloud/_git/app",
            "https://fabrikam.visualstudio.com/DefaultCollection/Fiber%20Cloud/_git/app",
            "https://fabrikam.visualstudio.com/defaultcollection/Fiber%20Cloud/_git/app",
            "fabrikam@vs-ssh.visualstudio.com:v3/fabrikam/Fiber%20Cloud/app",
        ] {
            expect(url, "dev.azure.com", "fabrikam/Fiber Cloud/app");
        }
        expect(
            "https://dev.azure.com/fabrikam/_git/Fiber",
            "dev.azure.com",
            "fabrikam/Fiber/Fiber",
        );
        assert_eq!(hosted_repository("/srv/git/engine.git"), None);
        assert_eq!(hosted_repository("file:///srv/git/engine.git"), None);
        assert_eq!(hosted_repository("https://github.com/ada"), None);
    }
}
