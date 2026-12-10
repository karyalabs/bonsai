//! Azure DevOps Services (`dev.azure.com`) and Azure DevOps Server (a
//! company's own, such as `https://tfs.example.com/tfs/DefaultCollection`):
//! REST 7.1 with a personal access token, sent as Basic auth with an empty
//! user name. A server too old for 7.1 (Server 2020 has 6.0, 2022 has 7.0)
//! says so, and requests drop to the newest version it names.
//!
//! A repository's full name is `organization/project/repository`; on a
//! server the collection stands in for the organization. The account
//! remembers one organization or collection, in its API URL, for listing
//! repositories; everything else reads it from the full name.

mod collaboration;
mod diff;
mod inbox;
mod readiness;
mod timeline;
mod work_items;

use std::{collections::BTreeMap, sync::Mutex};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Account, AssetUpload, AttachTo, BoxFuture, Capabilities, ChangedFile, ChangedFiles, Check,
    CheckState, CiArtifact, CiRun, Comment, Discussion, Error, FileChange, HttpClient,
    InvolvedPull, Involvement, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, Label, LineComment,
    LineTarget, MergeOptions, NewIssue, NewPullRequest, NewRepository, Notification,
    NotificationPoll, Page, PendingApproval, Person, Provider, ProviderKind, PullCommit,
    PullCommits, PullRequest, RemoteRepository, RepositoryQuery, Request, Response, Result,
    RunInputs, StateFilter, TimelineEvent, Verdict, Workflow, attachment_markdown, commit_title,
    path_on_host, percent_encode, remote_url,
    types::{image_bytes, image_request},
};

/// What uploading an attachment answers: where it is.
#[derive(Deserialize)]
struct UploadedAttachment {
    url: String,
}

/// The web and API host of Azure DevOps Services.
pub const HOST: &str = "dev.azure.com";
const CLOUD: &str = "https://dev.azure.com";
const VERSION: &str = "api-version=7.1";
/// The versions a server that refuses one is tried with, newest first,
/// when its answer doesn't name the newest it has: Server 2022 has 7.0,
/// Server 2020 6.0, Server 2019 5.0.
const OLDER_VERSIONS: [(u32, u32); 4] = [(7, 0), (6, 0), (5, 1), (5, 0)];
const PER_PAGE: u32 = 50;
/// How many of the files an iteration changes are asked for at once.
const CHANGES_PAGE: usize = 100;
/// How many of a pull request's changed files have their lines made, two
/// blobs read for each: the files after these are listed without lines.
const MOST_DIFFED_FILES: usize = 150;
/// How many pages of 100 of a pull request's commits are read at most, as
/// on the other hosts.
const COMMIT_PAGES: usize = 10;
/// The identity Azure DevOps gives a request it doesn't know the sender of.
const ANONYMOUS: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

/// Where an Azure DevOps organization, or a server's collection, lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    /// What comes before the organization or collection in every URL:
    /// `https://dev.azure.com`, or a server's `https://tfs.example.com/tfs`.
    pub base: String,
    /// The web host, lowercase, with a port when not the default.
    pub host: String,
    /// The organization or collection, when known.
    pub organization: Option<String>,
}

impl Instance {
    fn cloud(organization: Option<String>) -> Self {
        Self {
            base: CLOUD.to_owned(),
            host: HOST.to_owned(),
            organization,
        }
    }

    /// What the user typed or the account stored: `dev.azure.com/fabrikam`
    /// (or the other forms [`organization`] reads) for Azure DevOps
    /// Services, or a server's collection URL, such as
    /// `https://tfs.example.com/tfs/DefaultCollection` or
    /// `tfs.example.com:8443/DefaultCollection`. A server is reached over
    /// HTTPS only, so `http://` is not one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(org) = organization(text) {
            return Some(Self::cloud(Some(org)));
        }
        let lower = text.to_ascii_lowercase();
        let (scheme, rest) = match lower.find("://") {
            Some(i) => (&lower[..i], &text[i + 3..]),
            None => ("https", text),
        };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, h)| h)
            .to_ascii_lowercase();
        let name = authority.split(':').next().unwrap_or_default();
        if name == HOST || name.ends_with(".visualstudio.com") {
            // Azure DevOps Services, without an organization.
            return Some(Self::cloud(None));
        }
        if scheme != "https" {
            return None;
        }
        let host = server_host(&authority)?;
        // A repository's address names a project too, which can't be told
        // from a collection: the collection's own URL is wanted.
        if path.contains(['?', '#']) || path.split('/').any(|s| s == "_git") {
            return None;
        }
        // The collection is the last segment before any of Azure's own
        // pages (`_apis`, `_settings`), which start with `_`.
        let segments: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .take_while(|s| !s.starts_with('_'))
            .map(decode)
            .collect::<Option<_>>()?;
        let (organization, prefix) = match segments.split_last() {
            Some((last, prefix)) => (Some(last.clone()), prefix),
            None => (None, &[][..]),
        };
        if organization.as_deref().is_some_and(|c| !is_collection(c))
            || prefix.iter().any(|s| !is_collection(s))
        {
            return None;
        }
        let mut base = format!("https://{host}");
        for segment in prefix {
            base.push('/');
            base.push_str(&percent_encode(segment));
        }
        Some(Self {
            base,
            host,
            organization,
        })
    }

    /// Whether this is a company's own Azure DevOps Server.
    #[must_use]
    pub fn is_server(&self) -> bool {
        self.host != HOST
    }

    /// Whether `url` is an HTTPS address Azure DevOps answers downloads
    /// from, so the token may go with it: the server's own host, or for
    /// Azure DevOps Services `dev.azure.com` and `*.visualstudio.com`
    /// (an organization's old address and Azure Artifacts' storage, such
    /// as `artprodcus3.artifacts.visualstudio.com`).
    fn serves_downloads(&self, url: &str) -> bool {
        let Some(rest) = url.strip_prefix("https://") else {
            return false;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains('@') {
            return false;
        }
        let authority = authority.to_ascii_lowercase();
        // A host name and maybe a port, nothing else: a `\`, which some
        // URL readers take as a `/`, would end the host earlier than here.
        if !authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'))
        {
            return false;
        }
        let name = authority.strip_suffix(":443").unwrap_or(&authority);
        if self.is_server() {
            return name == self.host;
        }
        name == HOST || (name.ends_with(".visualstudio.com") && !name.contains(':'))
    }

    /// The organization's or collection's URL, which an account stores.
    #[must_use]
    pub fn api_url(&self) -> Option<String> {
        let org = self.organization.as_deref()?;
        Some(format!("{}/{}", self.base, percent_encode(org)))
    }

    /// The web page of a repository named `organization/project/repository`.
    #[must_use]
    pub fn web_home(&self, full_name: &str) -> String {
        let path = full_name.split('/').map(percent_encode).collect::<Vec<_>>();
        match path.as_slice() {
            [org, project, repo] => format!("{}/{org}/{project}/_git/{repo}", self.base),
            _ => format!("{}/{}", self.base, path.join("/")),
        }
    }

    /// The `collection/project/repository` a remote URL names on this
    /// server: `https://{host}/{base path}/{collection}/{project}/_git/{repo}`,
    /// or over SSH the same with or without the base path. `None` for
    /// Azure DevOps Services, whose remotes [`crate::hosted_repository`]
    /// reads, and for a remote on another host or collection.
    #[must_use]
    pub fn repository(&self, url: &str) -> Option<String> {
        if !self.is_server() {
            return None;
        }
        let collection = self.organization.as_deref()?;
        let (host, path) = remote_url::host_and_path(url)?;
        // The remote's port is its protocol's (SSH's 22, say), not the web's.
        let name = |h: &str| -> String {
            if let Some(rest) = h.strip_prefix('[') {
                rest.split(']').next().unwrap_or_default().to_owned()
            } else {
                h.split(':').next().unwrap_or_default().to_owned()
            }
        };
        if name(&host) != name(&self.host) {
            return None;
        }
        let segments: Vec<String> = path.split('/').map(decode).collect::<Option<_>>()?;
        let git = segments.iter().position(|s| s == "_git")?;
        let [repo] = &segments[git + 1..] else {
            return None;
        };
        let before = &segments[..git];
        let base_path: Vec<String> = self
            .base
            .split('/')
            .skip(3)
            .map(decode)
            .collect::<Option<_>>()?;
        let same = |a: &[String], b: &[String]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
        };
        // Past the base path (which SSH remotes can leave out): the
        // collection, then the project unless it's the project's default
        // repository, named like it.
        let rest =
            if before.len() >= base_path.len() && same(&before[..base_path.len()], &base_path) {
                &before[base_path.len()..]
            } else {
                before
            };
        let (found, project) = match rest {
            [found, project] => (found, project),
            [found] => (found, repo),
            _ => return None,
        };
        (found.eq_ignore_ascii_case(collection) && !project.is_empty() && !repo.is_empty())
            .then(|| format!("{collection}/{project}/{repo}"))
    }
}

/// A server's `host[:port]`, lowercase, without the default HTTPS port:
/// letters, digits, hyphens and dots, and a port of digits.
fn server_host(authority: &str) -> Option<String> {
    let (name, port) = match authority.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (authority, None),
    };
    let label_ok = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if name.is_empty() || !name.split('.').all(label_ok) {
        return None;
    }
    match port {
        None | Some("443") => Some(name.to_owned()),
        Some(port)
            if !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(format!("{name}:{port}"))
        }
        Some(_) => None,
    }
}

/// A collection's (or a server's virtual directory's) name, as Azure
/// DevOps Server allows it: up to 64 characters, none of
/// `\ / : * ? " < > ; # $ { } , + = [ ] |` or control characters, no `..`,
/// and not starting with `_` or starting or ending with `.`.
fn is_collection(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 64
        && !name.starts_with(['_', '.'])
        && !name.ends_with('.')
        && !name.contains("..")
        && !name
            .chars()
            .any(|c| c.is_control() || "\\/:*?\"<>;#${},+=[]|%".contains(c))
}

/// Undoes percent-encoding, as in `Default%20Collection`.
fn decode(segment: &str) -> Option<String> {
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

/// The organization or collection an account's API URL names, on Azure
/// DevOps Services or a server.
#[must_use]
pub fn collection(api_url: &str) -> Option<String> {
    Instance::parse(api_url)?.organization
}

/// The organization in what the user typed or the account stored:
/// `dev.azure.com/fabrikam`, `https://dev.azure.com/fabrikam/Project`, or
/// the older `fabrikam.visualstudio.com`.
#[must_use]
pub fn organization(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    let text = text
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let (host, path) = text.split_once('/').unwrap_or((text, ""));
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let org = if host == HOST {
        path.split('/').next().unwrap_or_default()
    } else if let Some(org) = host.strip_suffix(".visualstudio.com") {
        org
    } else if !host.contains('.') && path.is_empty() {
        // Just the organization's name.
        host
    } else {
        ""
    };
    // Organization names are letters, digits and hyphens; anything else
    // is not one, and must not reach a URL.
    (!org.is_empty() && org.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| org.to_owned())
}

/// The web page of a repository named `organization/project/repository`
/// on Azure DevOps Services.
#[must_use]
pub fn web_home(full_name: &str) -> String {
    Instance::cloud(None).web_home(full_name)
}

/// The three parts of `organization/project/repository`.
fn parts(full_name: &str) -> Result<(&str, &str, &str)> {
    let mut it = full_name.split('/');
    match (it.next(), it.next(), it.next(), it.next()) {
        (Some(org), Some(project), Some(repo), None)
            if !org.is_empty() && !project.is_empty() && !repo.is_empty() =>
        {
            Ok((org, project, repo))
        }
        _ => Err(Error::NotFound),
    }
}

fn strip_heads(name: &str) -> String {
    name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()
}

/// `major.minor` at the start of an `api-version` value, such as `7.1` in
/// `7.1-preview.4`.
fn version_number(value: &str) -> Option<(u32, u32)> {
    let number = value.split('-').next()?;
    let (major, minor) = number.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// `url` asking for no newer than `cap`: a preview stays a preview, of
/// whatever revision the server has.
fn capped(url: &str, cap: (u32, u32)) -> String {
    let Some(start) = url.find("api-version=").map(|i| i + "api-version=".len()) else {
        return url.to_owned();
    };
    let end = url[start..].find('&').map_or(url.len(), |i| start + i);
    let value = &url[start..end];
    if version_number(value).is_none_or(|v| v <= cap) {
        return url.to_owned();
    }
    let preview = if value.contains("-preview") {
        "-preview"
    } else {
        ""
    };
    format!(
        "{}{}.{}{preview}{}",
        &url[..start],
        cap.0,
        cap.1,
        &url[end..]
    )
}

/// `url` asking for a preview of the version it names.
fn as_preview(url: &str) -> Option<String> {
    let start = url.find("api-version=")? + "api-version=".len();
    let end = url[start..].find('&').map_or(url.len(), |i| start + i);
    let value = &url[start..end];
    (!value.contains("-preview"))
        .then(|| format!("{}{value}-preview{}", &url[..start], &url[end..]))
}

/// What a server said about the version a request asked for.
enum VersionRefusal {
    /// Too new: the newest the server has, when it said.
    OutOfRange(Option<(u32, u32)>),
    /// The version is a preview there, and must say so.
    PreviewOnly,
}

fn version_refusal(response: &Response) -> Option<VersionRefusal> {
    if response.status != 400 {
        return None;
    }
    let body = serde_json::from_slice::<ErrorBody>(&response.body).ok()?;
    let message = body.message.unwrap_or_default();
    let kind = body.type_key.unwrap_or_default();
    if kind == "VssVersionOutOfRangeException"
        || message.contains("is out of range for this server")
        || message.contains("outside the valid version range")
    {
        // "… The latest REST API version this server supports is 6.0."
        let latest = message
            .rsplit_once("supports is ")
            .and_then(|(_, v)| version_number(v.trim_end_matches('.').trim()));
        return Some(VersionRefusal::OutOfRange(latest));
    }
    (kind == "VssInvalidPreviewVersionException"
        || message.contains("-preview flag must be supplied"))
    .then_some(VersionRefusal::PreviewOnly)
}

/// The newest REST version each server said it has, by [`Instance::base`]:
/// a provider lives for one operation, and the next one shouldn't have to
/// be refused again to learn it.
static SERVER_VERSIONS: Mutex<BTreeMap<String, (u32, u32)>> = Mutex::new(BTreeMap::new());

pub struct AzureDevOps<C> {
    client: C,
    instance: Instance,
    /// The newest REST version the server has, once it refused a newer one.
    cap: Mutex<Option<(u32, u32)>>,
}

impl<C: HttpClient> AzureDevOps<C> {
    /// `host` is `dev.azure.com/{organization}` (or just `dev.azure.com`
    /// when only repository-scoped calls are made), or a server's
    /// collection URL, such as `tfs.example.com/tfs/DefaultCollection`.
    pub fn new(client: C, host: &str) -> Self {
        let instance = Instance::parse(host).unwrap_or_else(|| Instance::cloud(None));
        let cap = SERVER_VERSIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&instance.base)
            .copied();
        Self {
            client,
            instance,
            cap: Mutex::new(cap),
        }
    }

    fn host(&self) -> String {
        self.instance.host.clone()
    }

    /// `{base}/{org}/{project}/_apis`.
    fn project_api(&self, full_name: &str) -> Result<String> {
        let (org, project, _) = parts(full_name)?;
        Ok(format!(
            "{}/{}/{}/_apis",
            self.instance.base,
            percent_encode(org),
            percent_encode(project)
        ))
    }

    /// The repository's API URL; the API takes its name in place of its id.
    fn repo_api(&self, full_name: &str) -> Result<String> {
        let (_, _, repo) = parts(full_name)?;
        Ok(format!(
            "{}/git/repositories/{}",
            self.project_api(full_name)?,
            percent_encode(repo)
        ))
    }

    fn pull_api(&self, full_name: &str, number: u64) -> Result<String> {
        Ok(format!(
            "{}/pullRequests/{number}",
            self.repo_api(full_name)?
        ))
    }

    fn web_home(&self, full_name: &str) -> String {
        self.instance.web_home(full_name)
    }

    fn cap(&self) -> Option<(u32, u32)> {
        *self
            .cap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Lowers the cap, never raises it: requests in flight together may
    /// learn it in any order. One the server `named` as its newest is kept
    /// for later providers too; a guess is not.
    fn set_cap(&self, cap: (u32, u32), named: bool) {
        let mut mine = self
            .cap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *mine = Some(mine.map_or(cap, |old| old.min(cap)));
        drop(mine);
        if named && self.instance.is_server() {
            SERVER_VERSIONS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(self.instance.base.clone())
                .and_modify(|old| *old = (*old).min(cap))
                .or_insert(cap);
        }
    }

    async fn send(&self, request: Request, token: &str, accept: &str) -> Result<Response> {
        let mut request = request
            .header("Accept", accept)
            .header("User-Agent", "Bonsai")
            .header(
                "Authorization",
                format!("Basic {}", STANDARD.encode(format!(":{token}"))),
            );
        if let Some(cap) = self.cap() {
            request.url = capped(&request.url, cap);
        }
        // A server refuses a version it hasn't got; ask again with the
        // newest it has, and remember it.
        let mut tries = 0;
        let response = loop {
            // A file body, such as an attachment, streams from disk.
            let sent = if request.file.is_some() {
                self.client.upload(request.clone())
            } else {
                self.client.send(request.clone())
            };
            let response = sent.await.map_err(|message| Error::Network {
                host: self.host(),
                message,
            })?;
            tries += 1;
            if tries > OLDER_VERSIONS.len() + 1 {
                break response;
            }
            let asked = request
                .url
                .split_once("api-version=")
                .and_then(|(_, v)| version_number(v.split('&').next()?));
            let retry = match (version_refusal(&response), asked) {
                (Some(VersionRefusal::OutOfRange(latest)), Some(asked)) => {
                    let named = latest.filter(|latest| *latest < asked);
                    named
                        .or_else(|| OLDER_VERSIONS.into_iter().find(|v| *v < asked))
                        .map(|cap| {
                            self.set_cap(cap, named.is_some());
                            capped(&request.url, cap)
                        })
                }
                (Some(VersionRefusal::PreviewOnly), _) => as_preview(&request.url),
                _ => None,
            };
            match retry {
                Some(url) => request.url = url,
                None => break response,
            }
        };
        // A token Azure DevOps doesn't take gets its sign-in page, not an
        // error: with 203, as a redirect, or as the page a followed
        // redirect ends on.
        let html = response
            .header("Content-Type")
            .is_some_and(|kind| kind.trim_start().starts_with("text/html"));
        if matches!(response.status, 203 | 302) || (html && response.is_success()) {
            return Err(Error::Unauthorized(self.host()));
        }
        if response.is_success() {
            Ok(response)
        } else {
            Err(error(&response, &self.host()))
        }
    }

    fn parse<T: serde::de::DeserializeOwned>(&self, body: &[u8]) -> Result<T> {
        serde_json::from_slice(body).map_err(|error| Error::Parse {
            host: self.host(),
            message: error.to_string(),
        })
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, token: &str, url: String) -> Result<T> {
        let response = self
            .send(Request::get(url), token, "application/json")
            .await?;
        self.parse(&response.body)
    }

    async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        request: fn(String, Vec<u8>) -> Request,
        token: &str,
        url: String,
        body: &serde_json::Value,
    ) -> Result<T> {
        let response = self
            .send(
                request(url, body.to_string().into_bytes())
                    .header("Content-Type", "application/json"),
                token,
                "application/json",
            )
            .await?;
        self.parse(&response.body)
    }

    async fn me(&self, token: &str, org: &str) -> Result<Identity> {
        let data: ConnectionData = self
            .get(
                token,
                format!(
                    "{}/{}/_apis/connectionData",
                    self.instance.base,
                    percent_encode(org)
                ),
            )
            .await?;
        data.authenticated_user
            // Without a token it takes, Azure DevOps answers as Anonymous.
            .filter(|user| !user.id.is_empty() && user.id != ANONYMOUS)
            .ok_or_else(|| Error::Unauthorized(self.host()))
    }

    fn organization(&self) -> Result<&str> {
        self.instance.organization.as_deref().ok_or_else(|| {
            Error::Rejected(
                "This Azure DevOps account has no organization or collection. Connect it again in Accounts."
                    .to_owned(),
            )
        })
    }

    async fn list(&self, token: &str, query: &RepositoryQuery) -> Result<Page<RemoteRepository>> {
        let org = self.organization()?;
        let list: List<Repo> = self
            .get(
                token,
                format!(
                    "{}/{}/_apis/git/repositories?{VERSION}",
                    self.instance.base,
                    percent_encode(org)
                ),
            )
            .await?;
        let search = query.search.trim().to_lowercase();
        let mut items: Vec<RemoteRepository> = list
            .value
            .into_iter()
            .filter(|repo| !repo.is_disabled)
            .map(|repo| repo.into_remote(&self.instance, org))
            .filter(|repo| search.is_empty() || repo.full_name.to_lowercase().contains(&search))
            .collect();
        items.sort_by_key(|repo| repo.full_name.to_lowercase());
        Ok(Page { items, next: None })
    }

    async fn list_pulls(
        &self,
        token: &str,
        full_name: &str,
        query: &ItemQuery,
    ) -> Result<Page<PullRequest>> {
        let status = match query.state {
            StateFilter::Open => "active",
            StateFilter::Closed | StateFilter::All => "all",
        };
        let skip: u32 = query
            .cursor
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|_| Error::Rejected("That page link is not from Azure DevOps.".to_owned()))?
            .unwrap_or(0);
        let url = format!(
            "{}/pullrequests?searchCriteria.status={status}&$top={PER_PAGE}&$skip={skip}&{VERSION}",
            self.repo_api(full_name)?
        );
        let list: List<Pull> = self.get(token, url).await?;
        let full = u32::try_from(list.value.len()).unwrap_or(u32::MAX) >= PER_PAGE;
        Ok(Page {
            items: list
                .value
                .into_iter()
                .map(|pull| pull.into_pull_request(&self.web_home(full_name)))
                .filter(|pull| query.state.keeps(pull.state))
                .collect(),
            next: full.then(|| skip.saturating_add(PER_PAGE).to_string()),
        })
    }

    async fn pull(&self, token: &str, full_name: &str, number: u64) -> Result<Pull> {
        self.get(
            token,
            format!("{}?{VERSION}", self.pull_api(full_name, number)?),
        )
        .await
    }

    async fn threads(&self, token: &str, full_name: &str, number: u64) -> Result<Vec<Thread>> {
        self.threads_at(token, full_name, number, None).await
    }

    /// The pull request's threads, each where it is in `iteration` when
    /// one is given: Azure DevOps keeps a thread at the lines it was made
    /// on, in the diff that was showing then, and follows it to the diff
    /// of an iteration only when asked. The left side is the commit the
    /// two branches share (`$baseIteration=0`), as in the files listed.
    async fn threads_at(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        iteration: Option<u64>,
    ) -> Result<Vec<Thread>> {
        let tracked = iteration.map_or_else(String::new, |iteration| {
            format!("$iteration={iteration}&$baseIteration=0&")
        });
        let list: List<Thread> = self
            .get(
                token,
                format!(
                    "{}/threads?{tracked}{VERSION}",
                    self.pull_api(full_name, number)?
                ),
            )
            .await?;
        Ok(list
            .value
            .into_iter()
            .filter(|thread| !thread.is_deleted)
            .collect())
    }

    /// The pull request's threads, each where it is in the latest
    /// iteration, whose diff is the one that shows: a thread made
    /// before a push is otherwise still at the lines it was made on,
    /// which have since moved.
    async fn followed_threads(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Vec<Thread>> {
        let last = self.last_iteration(token, full_name, number).await?;
        match self.threads_at(token, full_name, number, last).await {
            // A server that won't follow them still lists them.
            Err(error) if last.is_some() && !error.is_no_answer() => {
                self.threads(token, full_name, number).await
            }
            threads => threads,
        }
    }

    /// The pull request's latest iteration: what its source branch last
    /// pushed, and what its files are listed for. `None` for a pull
    /// request with none (an old one, from before Azure DevOps kept
    /// them), or when the server wouldn't say; one that didn't answer
    /// fails the read.
    async fn last_iteration(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<u64>> {
        let url = format!("{}/iterations?{VERSION}", self.pull_api(full_name, number)?);
        match self.get::<List<Iteration>>(token, url).await {
            Ok(iterations) => Ok(iterations.value.iter().map(|i| i.id).max()),
            Err(error) if error.is_no_answer() => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// The files iteration `last` of the pull request at `pull` changes,
    /// [`CHANGES_PAGE`] a page, until a page is `enough` or there are
    /// [`crate::MOST_CHANGED_FILES`] files among them; whether the list
    /// goes on past what was read; and the error, when that is for a page
    /// that wasn't answered (see [`crate::http::later_page_unread`]).
    ///
    /// Azure DevOps answers a page with where the next one starts
    /// (`nextSkip`, and `nextTop` for how many it would hold), both 0 or
    /// left out on the last. A full page that names no next one is
    /// followed all the same, in case a server leaves them out: the page
    /// after the last is empty. That goes for the page that brings the
    /// files to the most that are read too: there are more only if the
    /// server says so, or the page after has some. A page that holds
    /// what an earlier one did (a server that takes no notice of where
    /// to start) ends the list.
    async fn iteration_changes(
        &self,
        token: &str,
        pull: &str,
        last: u64,
        enough: impl Fn(&[Change]) -> bool,
    ) -> Result<(Vec<Change>, bool, Option<Error>)> {
        let mut changes: Vec<Change> = Vec::new();
        let mut read_pages = crate::http::PagesRead::default();
        let mut pages = 0;
        // What is counted to the most are the entries that list as files.
        let mut files = 0;
        let mut skip = 0;
        loop {
            // The first page is asked for as it always was.
            let from = if skip == 0 {
                String::new()
            } else {
                format!("&$skip={skip}")
            };
            let url =
                format!("{pull}/iterations/{last}/changes?$top={CHANGES_PAGE}{from}&{VERSION}");
            let response = match self
                .send(Request::get(url), token, "application/json")
                .await
            {
                Ok(response) => response,
                // The pages before one that wasn't answered stay.
                Err(error) if crate::http::keeps_pages(&error, pages > 0) => {
                    return Ok((changes, true, Some(error)));
                }
                Err(error) => return Err(error),
            };
            let page: IterationChanges = self.parse(&response.body)?;
            if !read_pages.answers(&response.body) {
                return Ok((changes, page.next_top > 0, None));
            }
            pages += 1;
            let read = page.change_entries.len();
            let more = read > 0 && (page.next_top > 0 || read >= CHANGES_PAGE);
            let found = enough(&page.change_entries);
            files += page
                .change_entries
                .iter()
                .filter(|change| change.is_listed())
                .count();
            changes.extend(page.change_entries);
            if !more {
                return Ok((changes, false, None));
            }
            // With as many as are read, a server that says there is a
            // next page is believed; one that doesn't say is asked for
            // it, once. Before, a list of exactly that many with a full
            // last page was taken to go on.
            if found
                || files > crate::MOST_CHANGED_FILES
                || (files == crate::MOST_CHANGED_FILES && page.next_top > 0)
            {
                return Ok((changes, true, None));
            }
            skip = if page.next_skip > skip {
                page.next_skip
            } else {
                skip + read
            };
        }
    }

    /// What says which diff a new thread on `target`'s file was made on,
    /// so Azure DevOps can follow it through later pushes: the latest
    /// iteration against the commit the branches share (an iteration
    /// compared with itself is that, in Azure's terms), which is the diff
    /// the files are listed and shown for, and the number the file's
    /// change goes by in it. `None` when either isn't to be had: the
    /// thread is then made without, and stays on the lines it names.
    async fn thread_tracking(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        target: &LineTarget,
    ) -> Result<Option<serde_json::Value>> {
        let Some(last) = self.last_iteration(token, full_name, number).await? else {
            return Ok(None);
        };
        let is = |path: Option<&str>, wanted: &str| {
            path.is_some_and(|path| path.trim_start_matches('/') == wanted)
        };
        let old_path = target.old_path.as_deref();
        let is_file = |change: &Change| {
            is(
                change.item.as_ref().and_then(|item| item.path.as_deref()),
                &target.path,
            ) || old_path.is_some_and(|old| is(change.original_path.as_deref(), old))
        };
        // The same list the files are read from, as far along it as the
        // file is: one past the first page is found on its own page.
        let pull = self.pull_api(full_name, number)?;
        let changes = match self
            .iteration_changes(token, &pull, last, |page| page.iter().any(is_file))
            .await
        {
            // A page that wasn't answered may be the file's: as when
            // none was.
            Ok((changes, _, Some(error))) if !changes.iter().any(&is_file) => return Err(error),
            Ok((changes, ..)) => changes,
            Err(error) if error.is_no_answer() => return Err(error),
            Err(_) => return Ok(None),
        };
        let Some(id) = changes
            .iter()
            .find(|change| is_file(change))
            .and_then(|change| change.tracking_id)
            .filter(|id| *id > 0)
        else {
            return Ok(None);
        };
        Ok(Some(json!({
            "changeTrackingId": id,
            "iterationContext": {
                "firstComparingIteration": last,
                "secondComparingIteration": last,
            },
        })))
    }

    async fn new_thread(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        body: &str,
        context: Option<(serde_json::Value, Option<serde_json::Value>)>,
    ) -> Result<Thread> {
        let mut thread = json!({
            "comments": [{ "parentCommentId": 0, "content": body, "commentType": 1 }],
            "status": 1,
        });
        // Where it is in the file and, when known, in which diff.
        if let Some((context, tracking)) = context {
            thread["threadContext"] = context;
            if let Some(tracking) = tracking {
                thread["pullRequestThreadContext"] = tracking;
            }
        }
        self.send_json(
            Request::post,
            token,
            format!("{}/threads?{VERSION}", self.pull_api(full_name, number)?),
            &thread,
        )
        .await
    }

    async fn update_pull(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        body: &serde_json::Value,
    ) -> Result<Pull> {
        self.send_json(
            Request::patch,
            token,
            format!("{}?{VERSION}", self.pull_api(full_name, number)?),
            body,
        )
        .await
    }

    /// The builds of the repository, newest first, of one ref (such as
    /// `refs/heads/main`) when given.
    async fn builds(
        &self,
        token: &str,
        full_name: &str,
        git_ref: Option<&str>,
        top: u32,
    ) -> Result<Vec<Build>> {
        let repo = self.repo_id(token, full_name).await?;
        self.builds_of(token, full_name, &repo, git_ref, top).await
    }

    /// Builds filter by the repository's id, not its name.
    async fn repo_id(&self, token: &str, full_name: &str) -> Result<String> {
        let repo: Repo = self
            .get(token, format!("{}?{VERSION}", self.repo_api(full_name)?))
            .await?;
        Ok(repo.id)
    }

    /// [`Self::builds`] of the repository with id `repo`.
    async fn builds_of(
        &self,
        token: &str,
        full_name: &str,
        repo: &str,
        git_ref: Option<&str>,
        top: u32,
    ) -> Result<Vec<Build>> {
        let mut url = format!(
            "{}/build/builds?repositoryId={}&repositoryType=TfsGit&queryOrder=queueTimeDescending&$top={top}",
            self.project_api(full_name)?,
            percent_encode(repo)
        );
        if let Some(git_ref) = git_ref {
            url.push_str("&branchName=");
            url.push_str(&percent_encode(git_ref));
        }
        url.push('&');
        url.push_str(VERSION);
        let list: List<Build> = self.get(token, url).await?;
        Ok(list.value)
    }

    fn build_url(&self, full_name: &str, id: u64) -> Result<String> {
        Ok(format!(
            "{}/build/builds/{id}",
            self.project_api(full_name)?
        ))
    }
}

fn error(response: &Response, host: &str) -> Error {
    let message = serde_json::from_slice::<ErrorBody>(&response.body)
        .ok()
        .and_then(|body| body.message)
        .filter(|message| !message.is_empty());
    match response.status {
        401 => Error::Unauthorized(host.to_owned()),
        404 => Error::NotFound,
        429 => Error::RateLimited(
            host.to_owned(),
            crate::http::retry_at(response, Some("x-ratelimit-reset"), crate::token::now()),
        ),
        400 | 403 | 409 | 422 => match message {
            Some(message) => Error::Rejected(message),
            None => Error::Status {
                host: host.to_owned(),
                status: response.status,
            },
        },
        status => Error::Status {
            host: host.to_owned(),
            status,
        },
    }
}

/// Adds a check for the latest of each pipeline in `builds` (newest first),
/// of those on commit `sha` when given, unless one by its name is there.
fn add_builds(checks: &mut Vec<Check>, home: &str, builds: Vec<Build>, sha: Option<&str>) {
    for build in builds {
        if sha.is_some_and(|sha| build.source_version.as_deref() != Some(sha)) {
            continue;
        }
        let name = build.name();
        if checks.iter().any(|c| c.name == name) {
            continue;
        }
        checks.push(Check {
            run: Some(build.id),
            state: build_state(&build.status, build.result.as_deref()),
            url: Some(build.web_url(home)),
            job: None,
            name,
        });
    }
}

fn build_state(status: &str, result: Option<&str>) -> CheckState {
    if status != "completed" {
        return CheckState::Pending;
    }
    match result {
        Some("succeeded" | "partiallySucceeded" | "succeededWithIssues") => CheckState::Success,
        Some("failed") => CheckState::Failure,
        _ => CheckState::Skipped,
    }
}

impl<C: HttpClient> Provider for AzureDevOps<C> {
    fn kind(&self) -> ProviderKind {
        ProviderKind::AzureDevOps
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            create: false,
            create_in_organization: false,
            labels: false,
        }
    }

    fn can_upload_attachments(&self, _to: AttachTo) -> bool {
        true
    }

    // The most a single-request attachment upload takes: past it, Azure
    // DevOps wants chunks.
    fn attachment_limit(&self) -> Option<u64> {
        Some(130 * 1024 * 1024)
    }

    // A pull request keeps its own attachments; a work item's comment, or
    // anything not created yet, links one uploaded to the project's work
    // item attachments, which needs nothing to exist first.
    fn upload_attachment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        to: AttachTo,
        file: AssetUpload,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let url = match to {
                AttachTo::Item(ItemKind::PullRequest, number) => format!(
                    "{}/attachments/{}?{VERSION}",
                    self.pull_api(full_name, number)?,
                    percent_encode(&file.name)
                ),
                _ => format!(
                    "{}/wit/attachments?fileName={}&{VERSION}",
                    self.project_api(full_name)?,
                    percent_encode(&file.name)
                ),
            };
            let response = self
                .send(
                    Request::post(url, Vec::new())
                        .header("Content-Type", "application/octet-stream")
                        .file(crate::FileBody::Raw(file.path)),
                    token,
                    "application/json",
                )
                .await?;
            let uploaded: UploadedAttachment = self.parse(&response.body)?;
            Ok(attachment_markdown(&file.name, &uploaded.url))
        })
    }

    fn fetch_image<'a>(
        &'a self,
        token: &'a str,
        _full_name: &'a str,
        url: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            // Only the API's attachments (a work item's
            // `…/_apis/wit/attachments/<id>`, a pull request's
            // `…/_apis/git/…/attachments/<name>`), never a page that would
            // want a browser's sign-in, nor any other address a comment's
            // author wrote, which would be asked for with the token.
            let attachment = path_on_host(url, &self.instance.host)
                .and_then(|path| path.split_once("/_apis/"))
                .is_some_and(|(_, api)| {
                    api.starts_with("wit/attachments/")
                        || (api.starts_with("git/") && api.contains("/attachments/"))
                });
            if !attachment {
                return Err(Error::NotFound);
            }
            let response = self
                .send(image_request(url), token, "application/octet-stream")
                .await?;
            image_bytes(response.body)
        })
    }

    fn current_user<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Account>> {
        Box::pin(async move {
            let org = self.organization()?;
            let user = self.me(token, org).await?;
            // The sign-in address, when the identity carries one.
            let email = user
                .properties
                .as_ref()
                .and_then(|p| p.pointer("/Account/$value"))
                .and_then(serde_json::Value::as_str)
                .filter(|e| !e.is_empty())
                .map(str::to_owned);
            let display = user.provider_display_name.filter(|n| !n.is_empty());
            Ok(Account {
                kind: ProviderKind::AzureDevOps,
                host: self.host(),
                api_url: self.instance.api_url().unwrap_or_default(),
                username: email.or_else(|| display.clone()).unwrap_or(user.id),
                display_name: display,
                avatar_url: None,
            })
        })
    }

    fn repositories<'a>(
        &'a self,
        token: &'a str,
        query: &'a RepositoryQuery,
    ) -> BoxFuture<'a, Result<Page<RemoteRepository>>> {
        Box::pin(self.list(token, query))
    }

    fn repository<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let (org, _, _) = parts(full_name)?;
            let repo: Repo = self
                .get(token, format!("{}?{VERSION}", self.repo_api(full_name)?))
                .await?;
            Ok(repo.into_remote(&self.instance, org))
        })
    }

    fn create_repository<'a>(
        &'a self,
        _: &'a str,
        _: &'a NewRepository,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async {
            Err(Error::Rejected(
                "Bonsai can't create Azure DevOps repositories yet.".to_owned(),
            ))
        })
    }

    fn git_username(&self, account: &Account) -> String {
        // Azure DevOps takes a token with any user name; its clone URLs
        // carry the organization's.
        collection(&account.api_url).unwrap_or_else(|| account.username.clone())
    }

    fn pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<PullRequest>>> {
        Box::pin(self.list_pulls(token, full_name, query))
    }

    fn pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            let pull = self.pull(token, full_name, number).await?;
            Ok(pull.into_pull_request(&self.web_home(full_name)))
        })
    }

    /// Work items can be searched with WIQL; pull requests have no text
    /// search, so the app filters the loaded ones.
    fn searches_items(&self, kind: ItemKind) -> bool {
        kind == ItemKind::Issue
    }

    /// The project's Azure Boards work items, most recently changed first.
    fn issues<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<Issue>>> {
        Box::pin(self.work_items(token, full_name, query))
    }

    fn create_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewPullRequest,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            if new.head_repo.is_some() {
                return Err(Error::Rejected(
                    "Bonsai can't open Azure DevOps pull requests from a fork yet.".to_owned(),
                ));
            }
            let body = json!({
                "sourceRefName": format!("refs/heads/{}", new.head),
                "targetRefName": format!("refs/heads/{}", new.base),
                "title": new.title,
                "description": new.body,
                "isDraft": new.draft,
            });
            let pull: Pull = self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/pullrequests?{VERSION}", self.repo_api(full_name)?),
                    &body,
                )
                .await?;
            Ok(pull.into_pull_request(&self.web_home(full_name)))
        })
    }

    fn comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<Comment>>> {
        Box::pin(async move {
            if kind == ItemKind::Issue {
                return self.work_item_comments(token, full_name, number).await;
            }
            Ok(split_threads(self.threads(token, full_name, number).await?).0)
        })
    }

    fn events<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<TimelineEvent>>> {
        Box::pin(async move {
            if kind == ItemKind::Issue {
                return Ok(Vec::new());
            }
            self.pull_events(token, full_name, number).await
        })
    }

    fn merge_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        options: &'a MergeOptions,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            // Completing names the head commit the merge is for.
            let pull = self.pull(token, full_name, number).await?;
            let Some(head) = pull.last_merge_source_commit.map(|c| c.commit_id) else {
                return Err(Error::Rejected(
                    "Azure DevOps hasn't finished preparing this pull request. Try again in a moment."
                        .to_owned(),
                ));
            };
            if options
                .expected_head
                .as_ref()
                .is_some_and(|expected| !expected.eq_ignore_ascii_case(&head))
            {
                return Err(Error::HeadMoved);
            }
            // The pull request's own completion options (such as its work
            // items' transitions) stay as they are, but for those chosen
            // here.
            let mut completion = collaboration::completion_options(
                pull.completion_options,
                options,
                pull.fork_source.is_some(),
            );
            if let Some(kept) = completion.as_object_mut() {
                kept.remove("bypassPolicy");
                kept.remove("bypassReason");
            }
            let body = json!({
                "status": "completed",
                "lastMergeSourceCommit": { "commitId": head },
                "completionOptions": completion,
            });
            let pull = self.update_pull(token, full_name, number, &body).await?;
            match pull.merge_status.as_deref() {
                Some("conflicts" | "rejectedByPolicy" | "failure")
                    if pull.status != "completed" =>
                {
                    Err(Error::Rejected(pull.merge_failure_message.unwrap_or_else(
                        || "Azure DevOps could not complete the pull request.".to_owned(),
                    )))
                }
                _ => Ok(None),
            }
        })
    }

    fn create_issue<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewIssue,
    ) -> BoxFuture<'a, Result<Issue>> {
        Box::pin(self.create_work_item(token, full_name, new))
    }

    fn review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        verdict: Verdict,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let (org, _, _) = parts(full_name)?;
            let me = self.me(token, org).await?;
            // 10 approves; -5 is "Wait for author", Azure's request for
            // changes (-10 rejects outright).
            let vote = match verdict {
                Verdict::Approve => 10,
                Verdict::RequestChanges => -5,
            };
            let _: serde_json::Value = self
                .send_json(
                    Request::put,
                    token,
                    format!(
                        "{}/reviewers/{}?{VERSION}",
                        self.pull_api(full_name, number)?,
                        percent_encode(&me.id)
                    ),
                    &json!({ "vote": vote, "id": me.id }),
                )
                .await?;
            if !body.trim().is_empty() {
                self.new_thread(token, full_name, number, body, None)
                    .await?;
            }
            Ok(())
        })
    }

    fn line_comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<LineComment>>> {
        Box::pin(async move {
            let threads = self.followed_threads(token, full_name, number).await?;
            Ok(split_threads(threads).1)
        })
    }

    fn comments_with_line_comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> Option<BoxFuture<'a, Result<Discussion>>> {
        Some(Box::pin(async move {
            let threads = self.followed_threads(token, full_name, number).await?;
            Ok(split_threads(threads))
        }))
    }

    fn add_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        _head_sha: &'a str,
        target: &'a LineTarget,
        body: &'a str,
    ) -> BoxFuture<'a, Result<LineComment>> {
        Box::pin(async move {
            let position = |line: u32| json!({ "line": line, "offset": 1 });
            // A removed line is on the left side; anything else on the right.
            // A range is all on its last line's side: a first line on the
            // other side starts it at the line after.
            let context = match (target.new_line, target.old_line) {
                (Some(line), _) => {
                    let start = target
                        .start
                        .map_or(line, |s| s.new_line.unwrap_or(s.start_position.1));
                    json!({
                        "filePath": format!("/{}", target.path),
                        "rightFileStart": position(start.min(line)),
                        "rightFileEnd": position(line),
                    })
                }
                (None, Some(line)) => {
                    let start = target
                        .start
                        .map_or(line, |s| s.old_line.unwrap_or(s.start_position.0));
                    json!({
                        "filePath": format!("/{}", target.old_path.as_ref().unwrap_or(&target.path)),
                        "leftFileStart": position(start.min(line)),
                        "leftFileEnd": position(line),
                    })
                }
                (None, None) => {
                    return Err(Error::Rejected("Pick a line to comment on.".to_owned()));
                }
            };
            let tracking = self
                .thread_tracking(token, full_name, number, target)
                .await?;
            let thread = self
                .new_thread(token, full_name, number, body, Some((context, tracking)))
                .await?;
            thread
                .into_line_comments()
                .into_iter()
                .next()
                .ok_or_else(|| Error::Parse {
                    host: self.host(),
                    message: "the new thread has no comment".to_owned(),
                })
        })
    }

    fn reply_to_thread<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        thread: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<Comment>> {
        Box::pin(async move {
            let id: u64 = thread.parse().map_err(|_| Error::NotFound)?;
            let comment: ThreadComment = self
                .send_json(
                    Request::post,
                    token,
                    format!(
                        "{}/threads/{id}/comments?{VERSION}",
                        self.pull_api(full_name, number)?
                    ),
                    &json!({ "content": body, "parentCommentId": 1, "commentType": 1 }),
                )
                .await?;
            Ok(comment.into_comment(id))
        })
    }

    fn set_thread_resolved<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        thread: &'a str,
        resolved: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let id: u64 = thread.parse().map_err(|_| Error::NotFound)?;
            let _: serde_json::Value = self
                .send_json(
                    Request::patch,
                    token,
                    format!(
                        "{}/threads/{id}?{VERSION}",
                        self.pull_api(full_name, number)?
                    ),
                    &json!({ "status": if resolved { "fixed" } else { "active" } }),
                )
                .await?;
            Ok(())
        })
    }

    fn changed_file_list<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<ChangedFiles>> {
        Box::pin(async move {
            let pull = self.pull_api(full_name, number)?;
            let iterations: List<Iteration> = self
                .get(token, format!("{pull}/iterations?{VERSION}"))
                .await?;
            let Some(last) = iterations.value.iter().map(|i| i.id).max() else {
                return Ok(ChangedFiles::default());
            };
            // Every page of them, up to the most that are read.
            let (changes, more, unread) = self
                .iteration_changes(token, &pull, last, |_| false)
                .await?;
            let (mut files, mut sides): (Vec<ChangedFile>, Vec<diff::Sides>) = changes
                .into_iter()
                .filter_map(Change::into_changed_file)
                .unzip();
            // The most are counted in files, not in the list's entries:
            // one that names no file isn't shown.
            let more = more || files.len() > crate::MOST_CHANGED_FILES;
            files.truncate(crate::MOST_CHANGED_FILES);
            sides.truncate(crate::MOST_CHANGED_FILES);
            // Each file's lines take reading its two blobs: only the
            // first files' are, and the others show without theirs.
            sides.truncate(MOST_DIFFED_FILES);
            // The list has no hunks: they are made from each file's two
            // blobs, and counted as they are made. They have no file
            // header to tell from a line such as `-- note` taken away.
            // A blob that isn't answered ends the reads, and the files
            // from it on show without their lines, with why. Before, it
            // failed the whole read, files and all.
            let (hunks, lines_unread) = self.file_hunks(token, full_name, sides).await?;
            for (file, hunks) in files.iter_mut().zip(hunks) {
                if let Some(hunks) = hunks {
                    (file.additions, file.deletions) = (hunks.additions, hunks.deletions);
                    file.patch = Some(hunks.text);
                }
            }
            Ok(ChangedFiles {
                files,
                more,
                unread: unread.map(|error| error.to_string()),
                lines_unread,
            })
        })
    }

    /// The pull request's own completion options, which auto-complete
    /// sets: left unset, completing keeps the branch.
    fn deletes_branch_on_merge<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async move {
            let pull = self.pull(token, full_name, number).await?;
            Ok(Some(
                pull.completion_options
                    .as_ref()
                    .and_then(|c| c.get("deleteSourceBranch"))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            ))
        })
    }

    fn can_find_commit_pulls(&self) -> bool {
        true
    }

    fn commit_pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<PullRequest>>> {
        Box::pin(async move {
            // The pull requests the commit was in, and the one it merged.
            let body = json!({
                "queries": [
                    { "type": "commit", "items": [sha] },
                    { "type": "lastMergeCommit", "items": [sha] },
                ],
            });
            let found: PullQuery = match self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/pullrequestquery?{VERSION}", self.repo_api(full_name)?),
                    &body,
                )
                .await
            {
                Ok(found) => found,
                Err(Error::NotFound) => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
            let home = self.web_home(full_name);
            let mut pulls: Vec<PullRequest> = Vec::new();
            for pull in found
                .results
                .into_iter()
                .flat_map(|by_commit| by_commit.into_values().flatten())
            {
                if pulls.iter().all(|seen| seen.number != pull.id) {
                    pulls.push(pull.into_pull_request(&home));
                }
            }
            Ok(pulls)
        })
    }

    fn pull_commit_list<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullCommits>> {
        Box::pin(async move {
            // 100 a page, the next one by the token the answer's header
            // gives: Azure DevOps lists the newest first, so a pull
            // request with more commits than are read keeps its latest.
            let first = format!(
                "{}/commits?$top=100&{VERSION}",
                self.pull_api(full_name, number)?
            );
            let mut listed: Vec<CommitRef> = Vec::new();
            let mut url = Some(first.clone());
            let mut tokens = std::collections::HashSet::new();
            let mut read = crate::http::PagesRead::default();
            for _ in 0..COMMIT_PAGES {
                let Some(this) = url.take() else { break };
                let response = self
                    .send(Request::get(this), token, "application/json")
                    .await?;
                // A page that holds what an earlier one did, from a
                // server that takes no notice of the token, ends the
                // list.
                if !read.answers(&response.body) {
                    break;
                }
                let page: List<CommitRef> = self.parse(&response.body)?;
                // A token already followed isn't again.
                url = response
                    .header("x-ms-continuationtoken")
                    .filter(|next| !next.is_empty() && !page.value.is_empty())
                    .filter(|next| tokens.insert((*next).to_owned()))
                    .map(|next| format!("{first}&continuationToken={}", percent_encode(next)));
                listed.extend(page.value);
            }
            let home = self.web_home(full_name);
            let mut commits: Vec<PullCommit> = listed
                .into_iter()
                .map(|commit| {
                    let author = commit.author.unwrap_or_default();
                    PullCommit {
                        title: commit_title(&commit.comment.unwrap_or_default()),
                        author: author.name.unwrap_or_default(),
                        created_at: author.date.unwrap_or_default(),
                        web_url: Some(format!("{home}/commit/{}", commit.commit_id)),
                        sha: commit.commit_id,
                    }
                })
                .collect();
            commits.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            // A page still named after the last one read: there are more.
            Ok(PullCommits {
                commits,
                more: url.is_some(),
            })
        })
    }

    fn checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        Box::pin(async move {
            let mut checks = Vec::new();
            let builds = self.builds(token, full_name, None, 50).await?;
            add_builds(&mut checks, &self.web_home(full_name), builds, Some(sha));
            checks.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(checks)
        })
    }

    fn pull_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        Box::pin(async move {
            let mut checks = Vec::new();
            // Pull request builds run on the merge with the target branch.
            let merge = format!("refs/pull/{number}/merge");
            let repo = self.repo_id(token, full_name).await?;
            let builds = self
                .builds_of(token, full_name, &repo, Some(&merge), 50)
                .await?;
            add_builds(&mut checks, &self.web_home(full_name), builds, None);
            // Pipelines that ran on the head commit itself, as on a push.
            let builds = self.builds_of(token, full_name, &repo, None, 50).await?;
            add_builds(&mut checks, &self.web_home(full_name), builds, Some(sha));
            // Statuses other services posted to the pull request.
            let mut statuses: Vec<PullStatus> = self
                .get::<List<PullStatus>>(
                    token,
                    format!("{}/statuses?{VERSION}", self.pull_api(full_name, number)?),
                )
                .await?
                .value;
            // Every iteration's are kept; the newest of each context counts.
            statuses.sort_by_key(|s| std::cmp::Reverse(s.id));
            for status in statuses {
                let Some(name) = status.name() else {
                    continue;
                };
                if checks.iter().any(|c| c.name == name) {
                    continue;
                }
                checks.push(Check {
                    run: None,
                    state: match status.state.as_deref() {
                        Some("succeeded") => CheckState::Success,
                        Some("failed" | "error") => CheckState::Failure,
                        Some("pending") => CheckState::Pending,
                        _ => CheckState::Skipped,
                    },
                    url: status.target_url.filter(|u| !u.is_empty()),
                    job: None,
                    name,
                });
            }
            checks.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(checks)
        })
    }

    fn can_rerun_checks(&self) -> bool {
        true
    }

    /// The failed builds on the commit, each retried: its failed jobs
    /// run again in the same build.
    fn rerun_failed_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async move {
            let checks = self.checks(token, full_name, sha).await?;
            crate::types::rerun_failed_runs(self, token, full_name, &checks).await
        })
    }

    /// A pull request's builds run on its merge with the target branch,
    /// which the head commit's checks don't hold. Only the pull
    /// request's own are retried: the builds of its merge made for the
    /// head it has now (an older iteration's are of code that is gone),
    /// and builds of the head commit that were made for a pull request,
    /// not the branch's own CI or one somebody queued.
    fn rerun_failed_pull_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async move {
            let merge = format!("refs/pull/{number}/merge");
            let repo = self.repo_id(token, full_name).await?;
            let on_merge = self
                .builds_of(token, full_name, &repo, Some(&merge), 50)
                .await?;
            let on_head = self.builds_of(token, full_name, &repo, None, 50).await?;
            // The latest of each pipeline, as the checks show them: the
            // merge's first, newest first.
            let mut latest: Vec<&Build> = Vec::new();
            let on_head = on_head
                .iter()
                .filter(|build| build.source_version.as_deref() == Some(sha));
            for build in on_merge.iter().chain(on_head) {
                if !latest.iter().any(|seen| seen.name() == build.name()) {
                    latest.push(build);
                }
            }
            let mut again: Vec<u64> = latest
                .into_iter()
                .filter(|build| {
                    build_state(&build.status, build.result.as_deref()) == CheckState::Failure
                        && build.is_of_pull(number, sha)
                })
                .map(|build| build.id)
                .collect();
            again.sort_unstable();
            if again.is_empty() {
                return Err(crate::types::no_failed_runs(self, " of this pull request"));
            }
            crate::types::rerun_runs(self, token, full_name, &again).await
        })
    }

    fn merge_readiness<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<crate::MergeReadiness>>> {
        Box::pin(self.readiness(token, full_name, number))
    }

    fn can_comment_on_line_ranges(&self) -> bool {
        true
    }

    fn can_list_runs(&self) -> bool {
        true
    }

    fn ci_runs<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<CiRun>>> {
        Box::pin(async move {
            Ok(self
                .builds(
                    token,
                    full_name,
                    branch.map(|b| format!("refs/heads/{b}")).as_deref(),
                    30,
                )
                .await?
                .into_iter()
                .map(|build| build.into_run(&self.web_home(full_name)))
                .collect())
        })
    }

    fn ci_run_jobs<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        Box::pin(async move {
            let timeline: Timeline = self
                .get(
                    token,
                    format!("{}/timeline?{VERSION}", self.build_url(full_name, id)?),
                )
                .await?;
            let web = format!(
                "{}/_build/results?buildId={id}",
                self.web_home(full_name)
                    .split("/_git/")
                    .next()
                    .unwrap_or_default()
            );
            let mut jobs: Vec<TimelineRecord> = timeline
                .records
                .into_iter()
                .filter(|record| record.kind == "Job")
                .collect();
            jobs.sort_by_key(|record| record.order.unwrap_or(i64::MAX));
            Ok(jobs
                .into_iter()
                .map(|record| Check {
                    run: None,
                    state: match record.state.as_deref() {
                        Some("completed") => match record.result.as_deref() {
                            Some("succeeded" | "succeededWithIssues") => CheckState::Success,
                            Some("failed" | "abandoned") => CheckState::Failure,
                            _ => CheckState::Skipped,
                        },
                        _ => CheckState::Pending,
                    },
                    url: Some(web.clone()),
                    job: record.log.map(|log| log.id.to_string()),
                    name: record.name,
                })
                .collect())
        })
    }

    fn ci_job_log<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
        job: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let log: u64 = job.parse().map_err(|_| Error::NotFound)?;
            let response = self
                .send(
                    Request::get(format!(
                        "{}/logs/{log}?{VERSION}",
                        self.build_url(full_name, run)?
                    )),
                    token,
                    "text/plain",
                )
                .await?;
            // Some servers answer with the lines as JSON whatever is asked.
            if let Ok(lines) = serde_json::from_slice::<List<String>>(&response.body) {
                return Ok(lines.value.join("\n"));
            }
            Ok(String::from_utf8_lossy(&response.body).into_owned())
        })
    }

    fn rerun_ci_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
        failed_only: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = self.build_url(full_name, id)?;
            if failed_only {
                // Retrying runs the failed jobs again in the same build.
                let _: serde_json::Value = self
                    .send_json(
                        Request::patch,
                        token,
                        format!("{url}?retry=true&{VERSION}"),
                        &json!({}),
                    )
                    .await?;
                return Ok(());
            }
            // All jobs: queue the pipeline again on the same commit.
            let build: Build = self.get(token, format!("{url}?{VERSION}")).await?;
            let Some(definition) = build.definition else {
                return Err(Error::NotFound);
            };
            let _: serde_json::Value = self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/build/builds?{VERSION}", self.project_api(full_name)?),
                    &json!({
                        "definition": { "id": definition.id },
                        "sourceBranch": build.source_branch,
                        "sourceVersion": build.source_version,
                    }),
                )
                .await?;
            Ok(())
        })
    }

    fn can_list_artifacts(&self) -> bool {
        true
    }

    /// A build's published artifacts: a file container (`PublishBuildArtifacts`)
    /// downloads from the API, a pipeline artifact (`PublishPipelineArtifact`)
    /// from Azure Artifacts' storage; each says where in `downloadUrl`.
    /// Azure keeps them as long as the build, so none has expired.
    fn ci_artifacts<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiArtifact>>> {
        Box::pin(async move {
            let list: List<BuildArtifact> = self
                .get(
                    token,
                    format!("{}/artifacts?{VERSION}", self.build_url(full_name, run)?),
                )
                .await?;
            let mut artifacts: Vec<CiArtifact> =
                list.value
                    .into_iter()
                    .map(|artifact| {
                        let resource = artifact.resource.unwrap_or_default();
                        CiArtifact {
                            id: artifact
                                .id
                                .map_or_else(|| artifact.name.clone(), |id| id.to_string()),
                            file_name: format!(
                                "{}.zip",
                                crate::types::safe_file_name(&artifact.name, "artifact")
                            ),
                            size: resource.properties.get("artifactsize").and_then(
                                |size| match size {
                                    serde_json::Value::String(size) => size.parse().ok(),
                                    size => size.as_u64(),
                                },
                            ),
                            name: artifact.name,
                            expired: false,
                            expires_at: None,
                            download_url: resource.download_url.filter(|url| !url.is_empty()),
                        }
                    })
                    .collect();
            artifacts.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(artifacts)
        })
    }

    /// From the artifact's `downloadUrl`, with the token only where Azure
    /// DevOps itself answers: the organization's host, or Azure
    /// Artifacts' `*.artifacts.visualstudio.com` storage for Azure DevOps
    /// Services; a server's own host.
    fn download_ci_artifact<'a>(
        &'a self,
        token: &'a str,
        _full_name: &'a str,
        artifact: &'a CiArtifact,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = artifact.download_url.as_deref().ok_or_else(|| {
                Error::Rejected(format!(
                    "Azure DevOps gives no download link for {}.",
                    artifact.name
                ))
            })?;
            if !self.instance.serves_downloads(url) {
                return Err(Error::Rejected(format!(
                    "{} isn't on Azure DevOps, so Bonsai won't send your token there.",
                    url_host(url).unwrap_or(url)
                )));
            }
            let request = Request::get(url.to_owned())
                .header("Accept", "application/zip, application/octet-stream")
                .header("User-Agent", "Bonsai")
                .header(
                    "Authorization",
                    format!("Basic {}", STANDARD.encode(format!(":{token}"))),
                );
            let response = self
                .client
                .download(request, dest)
                .await
                .map_err(|message| Error::Network {
                    host: self.host(),
                    message,
                })?;
            let html = response
                .header("Content-Type")
                .is_some_and(|kind| kind.trim_start().starts_with("text/html"));
            if matches!(response.status, 203 | 302) || (html && response.is_success()) {
                let _ = std::fs::remove_file(dest);
                return Err(Error::Unauthorized(self.host()));
            }
            if response.is_success() {
                Ok(())
            } else {
                Err(error(&response, &self.host()))
            }
        })
    }

    fn cancel_ci_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let _: serde_json::Value = self
                .send_json(
                    Request::patch,
                    token,
                    format!("{}?{VERSION}", self.build_url(full_name, id)?),
                    &json!({ "status": "cancelling" }),
                )
                .await?;
            Ok(())
        })
    }

    fn can_approve_deployments(&self) -> bool {
        true
    }

    /// The run's approval checks still waiting, from its timeline's
    /// `Checkpoint.Approval` records (whose ids are the approvals'), read
    /// with their approvers and this account's permissions
    /// (`GET _apis/pipelines/approvals`).
    fn pending_approvals<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<PendingApproval>>> {
        Box::pin(async move {
            let timeline: Timeline = self
                .get(
                    token,
                    format!("{}/timeline?{VERSION}", self.build_url(full_name, run)?),
                )
                .await?;
            let waiting: Vec<(String, String)> = timeline
                .records
                .iter()
                .filter(|r| {
                    r.kind == "Checkpoint.Approval" && r.state.as_deref() != Some("completed")
                })
                .filter_map(|r| Some((r.id.clone()?, stage_of(&timeline.records, r))))
                .collect();
            if waiting.is_empty() {
                return Ok(Vec::new());
            }
            let ids: Vec<&str> = waiting.iter().map(|(id, _)| id.as_str()).collect();
            let approvals: List<Approval> = self
                .get(
                    token,
                    format!(
                        "{}/pipelines/approvals?approvalIds={}&$expand=steps,permissions&{VERSION}",
                        self.project_api(full_name)?,
                        ids.join(",")
                    ),
                )
                .await?;
            Ok(approvals
                .value
                .into_iter()
                .filter(|a| a.status.as_deref().is_none_or(|s| s == "pending"))
                // Only this run's: an approval that names another run is
                // never offered here.
                .filter(|a| a.run().is_none_or(|owner| owner == run))
                // And only one the timeline listed.
                .filter(|a| waiting.iter().any(|(id, _)| id.eq_ignore_ascii_case(&a.id)))
                .map(|a| PendingApproval {
                    environment: waiting
                        .iter()
                        .find(|(id, _)| id.eq_ignore_ascii_case(&a.id))
                        .map_or_default(|(_, stage)| stage.clone()),
                    can_approve: a
                        .permissions
                        .as_deref()
                        .map(|p| p.split(',').any(|p| p.trim() == "update")),
                    reviewers: a
                        .steps
                        .into_iter()
                        .filter_map(|step| step.assigned_approver?.display_name)
                        .collect(),
                    id: a.id,
                })
                .collect())
        })
    }

    /// `PATCH _apis/pipelines/approvals` with each approval's new status.
    fn review_deployments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _run: u64,
        approvals: &'a [PendingApproval],
        approve: bool,
        comment: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let status = if approve { "approved" } else { "rejected" };
            let body: Vec<serde_json::Value> = approvals
                .iter()
                .map(|a| json!({ "approvalId": a.id, "status": status, "comment": comment.trim() }))
                .collect();
            let _: serde_json::Value = self
                .send_json(
                    Request::patch,
                    token,
                    format!(
                        "{}/pipelines/approvals?{VERSION}",
                        self.project_api(full_name)?
                    ),
                    &serde_json::Value::Array(body),
                )
                .await?;
            Ok(())
        })
    }

    fn can_start_runs(&self) -> bool {
        true
    }

    /// The repository's pipelines (build definitions) that can be queued.
    fn workflows<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Workflow>>> {
        Box::pin(self.pipelines(token, full_name))
    }

    fn start_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        workflow: &'a str,
        branch: &'a str,
        inputs: &'a RunInputs,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.queue_build(token, full_name, workflow, branch, inputs))
    }

    fn can_list_notifications(&self) -> bool {
        true
    }

    fn notifications<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Notification>>> {
        Box::pin(self.repository_inbox(token, full_name))
    }

    /// Needs the account's organization or collection to search in.
    fn can_list_all_notifications(&self) -> bool {
        self.instance.organization.is_some()
    }

    fn all_notifications<'a>(
        &'a self,
        token: &'a str,
        _last_modified: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll>> {
        Box::pin(self.whole_inbox(token))
    }

    fn keeps_read_state(&self) -> bool {
        false
    }

    /// Azure DevOps keeps no read state: the app keeps it.
    fn mark_notification_read<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Azure DevOps keeps no read state: the app keeps it.
    fn mark_all_notifications_read<'a>(
        &'a self,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Needs the account's organization or collection to search in.
    fn can_list_involved(&self) -> bool {
        self.instance.organization.is_some()
    }

    fn involved_pull_requests<'a>(
        &'a self,
        token: &'a str,
        involvement: Involvement,
    ) -> BoxFuture<'a, Result<Vec<InvolvedPull>>> {
        Box::pin(self.involved(token, involvement))
    }

    fn can_request_reviewers(&self) -> bool {
        true
    }

    /// The members of the project's teams.
    fn reviewer_candidates<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Person>>> {
        Box::pin(self.reviewer_people(token, full_name))
    }

    fn request_reviewers<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewers: &'a [crate::Reviewer],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.add_reviewers(token, full_name, number, reviewers))
    }

    /// Every reviewer, people and groups, by their vote.
    fn reviewer_states<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<crate::ReviewerStatus>>>> {
        Box::pin(async move {
            let pull = self.pull(token, full_name, number).await?;
            Ok(Some(
                pull.reviewers
                    .into_iter()
                    .filter_map(Reviewer::into_status)
                    .collect(),
            ))
        })
    }

    fn can_remove_reviewers(&self) -> bool {
        true
    }

    fn remove_reviewer<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewer: &'a crate::Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.remove_pull_reviewer(token, full_name, number, reviewer))
    }

    fn can_set_draft(&self) -> bool {
        true
    }

    fn set_draft<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        draft: bool,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            self.update_pull(token, full_name, number, &json!({ "isDraft": draft }))
                .await?;
            Ok(None)
        })
    }

    /// Azure's auto-complete: it completes the pull request once every
    /// required policy passes.
    fn can_auto_merge(&self) -> bool {
        true
    }

    fn set_auto_merge<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        options: Option<&'a MergeOptions>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.set_auto_complete(token, full_name, number, options))
    }

    fn can_edit_comments(&self) -> bool {
        true
    }

    fn edit_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        id: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match kind {
                ItemKind::PullRequest => {
                    self.edit_pull_comment(token, full_name, number, id, body)
                        .await
                }
                ItemKind::Issue => {
                    self.edit_work_item_comment(token, full_name, number, id, body)
                        .await
                }
            }
        })
    }

    fn delete_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match kind {
                ItemKind::PullRequest => {
                    self.delete_pull_comment(token, full_name, number, id).await
                }
                ItemKind::Issue => {
                    self.delete_work_item_comment(token, full_name, number, id)
                        .await
                }
            }
        })
    }

    fn can_edit_line_comments(&self) -> bool {
        true
    }

    fn edit_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        id: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.edit_pull_comment(token, full_name, number, id, body))
    }

    fn delete_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.delete_pull_comment(token, full_name, number, id))
    }

    fn add_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        body: &'a str,
    ) -> BoxFuture<'a, Result<Comment>> {
        Box::pin(async move {
            if kind == ItemKind::Issue {
                return self
                    .add_work_item_comment(token, full_name, number, body)
                    .await;
            }
            let thread = self
                .new_thread(token, full_name, number, body, None)
                .await?;
            let id = thread.id;
            thread
                .comments
                .into_iter()
                .next()
                .map(|comment| comment.into_comment(id))
                .ok_or_else(|| Error::Parse {
                    host: self.host(),
                    message: "the new thread has no comment".to_owned(),
                })
        })
    }

    fn set_open<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        open: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if kind == ItemKind::Issue {
                return self
                    .set_work_item_open(token, full_name, number, open)
                    .await;
            }
            let status = if open { "active" } else { "abandoned" };
            self.update_pull(token, full_name, number, &json!({ "status": status }))
                .await?;
            Ok(())
        })
    }

    fn edit_item<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        edit: &'a ItemEdit,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if kind == ItemKind::Issue {
                return self.edit_work_item(token, full_name, number, edit).await;
            }
            let mut body = serde_json::Map::new();
            if let Some(title) = &edit.title {
                body.insert("title".into(), json!(title));
            }
            if let Some(description) = &edit.body {
                body.insert("description".into(), json!(description));
            }
            // Retargeting, where the organization has it turned on.
            if let Some(base) = &edit.base {
                body.insert("targetRefName".into(), json!(format!("refs/heads/{base}")));
            }
            if body.is_empty() {
                return Ok(());
            }
            self.update_pull(token, full_name, number, &body.into())
                .await?;
            Ok(())
        })
    }

    fn repo_labels<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<Vec<Label>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn pull_request_ref(&self, _: u64) -> Option<String> {
        // Azure DevOps publishes only the merge result (`refs/pull/N/merge`),
        // not the head of a pull request from a fork.
        None
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    message: Option<String>,
    type_key: Option<String>,
}

#[derive(Deserialize)]
struct List<T> {
    value: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionData {
    authenticated_user: Option<Identity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    #[serde(default)]
    id: String,
    provider_display_name: Option<String>,
    properties: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRef {
    name: String,
    visibility: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    id: String,
    name: String,
    project: ProjectRef,
    default_branch: Option<String>,
    remote_url: Option<String>,
    ssh_url: Option<String>,
    web_url: Option<String>,
    #[serde(default)]
    is_fork: bool,
    #[serde(default)]
    is_disabled: bool,
}

impl Repo {
    fn into_remote(self, instance: &Instance, org: &str) -> RemoteRepository {
        let full_name = format!("{org}/{}/{}", self.project.name, self.name);
        let home = instance.web_home(&full_name);
        RemoteRepository {
            owner: format!("{org}/{}", self.project.name),
            private: self.project.visibility.as_deref() != Some("public"),
            fork: self.is_fork,
            archived: self.is_disabled,
            default_branch: self.default_branch.as_deref().map(strip_heads),
            clone_https: self.remote_url.unwrap_or_else(|| home.clone()),
            clone_ssh: self.ssh_url,
            web_url: self.web_url.unwrap_or(home),
            updated_at: None,
            description: None,
            stars: None,
            language: None,
            name: self.name,
            full_name,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentityRef {
    /// Only where the inbox needs it.
    #[serde(default)]
    id: String,
    display_name: Option<String>,
    unique_name: Option<String>,
    image_url: Option<String>,
    #[serde(default)]
    is_container: bool,
}

impl IdentityRef {
    fn into_person(self) -> Person {
        Person {
            username: self
                .unique_name
                .clone()
                .or_else(|| self.display_name.clone())
                .unwrap_or_default(),
            display_name: self.display_name.filter(|n| !n.is_empty()),
            avatar_url: self.image_url,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reviewer {
    #[serde(default)]
    id: String,
    #[serde(default)]
    vote: i32,
    display_name: Option<String>,
    unique_name: Option<String>,
    image_url: Option<String>,
    #[serde(default)]
    has_declined: bool,
    /// A group or team rather than a person.
    #[serde(default)]
    is_container: bool,
}

impl Reviewer {
    /// Who it is, as Bonsai names reviewers: a person by unique name, a
    /// group by its unique name and display name.
    fn as_reviewer(&self) -> Option<crate::Reviewer> {
        let key = self
            .unique_name
            .clone()
            .or_else(|| self.display_name.clone())
            .filter(|k| !k.is_empty())?;
        Some(if self.is_container {
            crate::Reviewer::Team {
                name: self.display_name.clone().unwrap_or_else(|| key.clone()),
                slug: key,
            }
        } else {
            crate::Reviewer::Person(key)
        })
    }

    fn into_status(self) -> Option<crate::ReviewerStatus> {
        let reviewer = self.as_reviewer()?;
        let state = match self.vote {
            _ if self.has_declined => crate::ReviewState::Declined,
            // Approved, or approved with suggestions.
            v if v >= 5 => crate::ReviewState::Approved,
            // Rejected, or waiting for the author.
            v if v < 0 => crate::ReviewState::ChangesRequested,
            _ => crate::ReviewState::Requested,
        };
        Some(crate::ReviewerStatus {
            display_name: self
                .display_name
                .filter(|n| !n.is_empty() && !reviewer.is_team()),
            avatar_url: self.image_url,
            reviewer,
            state,
            review_id: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitId {
    commit_id: String,
}

#[derive(Deserialize)]
struct Tag {
    name: String,
}

/// What a pull request query found: for each query, the pull requests by
/// commit.
#[derive(Deserialize)]
struct PullQuery {
    #[serde(default)]
    results: Vec<BTreeMap<String, Vec<Pull>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    #[serde(rename = "pullRequestId")]
    id: u64,
    #[serde(default)]
    title: String,
    description: Option<String>,
    #[serde(default)]
    created_by: IdentityRef,
    status: String,
    #[serde(default)]
    is_draft: bool,
    source_ref_name: String,
    target_ref_name: String,
    last_merge_source_commit: Option<CommitId>,
    auto_complete_set_by: Option<IdentityRef>,
    #[serde(default)]
    labels: Vec<Tag>,
    #[serde(default)]
    reviewers: Vec<Reviewer>,
    creation_date: String,
    closed_date: Option<String>,
    merge_status: Option<String>,
    merge_failure_message: Option<String>,
    completion_options: Option<serde_json::Value>,
    repository: Option<PullRepository>,
    /// The fork a pull request's source branch is in, when it isn't this
    /// repository's.
    fork_source: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct PullProject {
    name: String,
}

/// The repository a pull request is in, as a project-wide list names it.
#[derive(Deserialize)]
struct PullRepository {
    name: String,
    project: PullProject,
}

impl Pull {
    /// `home` is the repository's web page.
    fn into_pull_request(self, home: &str) -> PullRequest {
        let state = match (self.status.as_str(), self.is_draft) {
            ("completed", _) => ItemState::Merged,
            ("abandoned", _) => ItemState::Closed,
            (_, true) => ItemState::Draft,
            _ => ItemState::Open,
        };
        PullRequest {
            number: self.id,
            title: self.title,
            body: self.description.unwrap_or_default(),
            author: self.created_by.into_person(),
            state,
            head: strip_heads(&self.source_ref_name),
            // A fork's branch isn't this repository's of the same name.
            head_fork: self.fork_source.as_ref().map(|fork| {
                let repository = &fork["repository"];
                match (
                    repository["project"]["name"].as_str(),
                    repository["name"].as_str(),
                ) {
                    (Some(project), Some(name)) => format!("{project}/{name}"),
                    (None, Some(name)) => name.to_owned(),
                    _ => crate::types::UNKNOWN_FORK.to_owned(),
                }
            }),
            head_sha: self.last_merge_source_commit.map(|c| c.commit_id),
            base: strip_heads(&self.target_ref_name),
            auto_merge: self.auto_complete_set_by.is_some(),
            labels: self
                .labels
                .into_iter()
                .map(|tag| Label {
                    name: tag.name,
                    color: None,
                })
                .collect(),
            reviewers: self
                .reviewers
                .iter()
                .filter(|r| r.vote == 0 && !r.has_declined)
                .filter_map(Reviewer::as_reviewer)
                .collect(),
            assignees: Vec::new(),
            milestone: None,
            comments: None,
            updated_at: self
                .closed_date
                .unwrap_or_else(|| self.creation_date.clone()),
            created_at: self.creation_date,
            web_url: format!("{home}/pullrequest/{}", self.id),
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
struct Position {
    line: u32,
}

/// A position when it names a line of a file, counted from 1. Anything
/// else is none: a thread followed to an iteration its line isn't in may
/// come back with a place that is no line, and must not fail the list.
fn position<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Position>, D::Error> {
    #[derive(Deserialize)]
    struct Loose {
        line: Option<i64>,
    }
    let loose = Option::<Loose>::deserialize(deserializer)?;
    Ok(loose
        .and_then(|loose| loose.line)
        .and_then(|line| u32::try_from(line).ok())
        .filter(|line| *line > 0)
        .map(|line| Position { line }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadContext {
    file_path: Option<String>,
    #[serde(default, deserialize_with = "position")]
    left_file_start: Option<Position>,
    #[serde(default, deserialize_with = "position")]
    left_file_end: Option<Position>,
    #[serde(default, deserialize_with = "position")]
    right_file_start: Option<Position>,
    #[serde(default, deserialize_with = "position")]
    right_file_end: Option<Position>,
}

impl ThreadContext {
    /// Whether it says where in a file the thread is.
    fn is_placed(&self) -> bool {
        self.file_path.as_deref().is_some_and(|p| !p.is_empty())
            && (self.left_file_start.is_some()
                || self.left_file_end.is_some()
                || self.right_file_start.is_some()
                || self.right_file_end.is_some())
    }
}

/// What a thread on a pull request's diff says of the diff.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullThreadContext {
    /// Filled in when the thread was followed to the iteration asked
    /// for: `threadContext` is then where it is there.
    tracking_criteria: Option<TrackingCriteria>,
}

/// Where a thread that was followed to another iteration was made: its
/// `origFilePath`, `origLeftFileStart` and so on.
#[derive(Deserialize)]
struct TrackingCriteria {
    #[serde(rename = "origFilePath")]
    file_path: Option<String>,
    #[serde(rename = "origLeftFileStart", default, deserialize_with = "position")]
    left_file_start: Option<Position>,
    #[serde(rename = "origLeftFileEnd", default, deserialize_with = "position")]
    left_file_end: Option<Position>,
    #[serde(rename = "origRightFileStart", default, deserialize_with = "position")]
    right_file_start: Option<Position>,
    #[serde(rename = "origRightFileEnd", default, deserialize_with = "position")]
    right_file_end: Option<Position>,
}

impl TrackingCriteria {
    fn into_context(self) -> ThreadContext {
        ThreadContext {
            file_path: self.file_path,
            left_file_start: self.left_file_start,
            left_file_end: self.left_file_end,
            right_file_start: self.right_file_start,
            right_file_end: self.right_file_end,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadComment {
    id: u64,
    #[serde(default)]
    author: IdentityRef,
    content: Option<String>,
    #[serde(default)]
    published_date: String,
    comment_type: Option<String>,
    #[serde(default)]
    is_deleted: bool,
}

impl ThreadComment {
    /// What people wrote, leaving out Azure's own notes such as votes.
    fn is_text(&self) -> bool {
        !self.is_deleted
            && !self.author.is_container
            && self.comment_type.as_deref() != Some("system")
            && self.content.as_deref().is_some_and(|c| !c.is_empty())
    }

    fn into_comment(self, thread: u64) -> Comment {
        Comment {
            id: format!("{thread}/{}", self.id),
            author: self.author.into_person(),
            body: self.content.unwrap_or_default(),
            created_at: self.published_date,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    id: u64,
    #[serde(default)]
    comments: Vec<ThreadComment>,
    /// Such as `CodeReviewThreadType` (`VoteUpdate` for a vote).
    properties: Option<serde_json::Value>,
    /// The people the properties name, by the keys they use.
    identities: Option<serde_json::Value>,
    published_date: Option<String>,
    status: Option<String>,
    #[serde(rename = "threadContext")]
    context: Option<ThreadContext>,
    #[serde(rename = "pullRequestThreadContext")]
    pull_context: Option<PullThreadContext>,
    #[serde(default)]
    is_deleted: bool,
}

/// A pull request's threads as Azure DevOps lists them, all at one
/// place, told apart: its conversation (the threads on no file), and
/// the comments on its diff's lines, each oldest first. All of them:
/// Azure DevOps answers with every thread at once, and cutting the list
/// here would drop the newest.
fn split_threads(threads: Vec<Thread>) -> Discussion {
    let (mut conversation, mut on_lines) = (Vec::new(), Vec::new());
    for mut thread in threads {
        thread.place();
        if thread.file_path().is_none() {
            let id = thread.id;
            conversation.extend(
                thread
                    .comments
                    .into_iter()
                    .filter(ThreadComment::is_text)
                    .map(|comment| comment.into_comment(id)),
            );
        } else {
            on_lines.extend(thread.into_line_comments());
        }
    }
    conversation.sort_by(|a: &Comment, b| a.created_at.cmp(&b.created_at));
    on_lines.sort_by(|a: &LineComment, b| a.comment.created_at.cmp(&b.comment.created_at));
    (conversation, on_lines)
}

impl Thread {
    fn file_path(&self) -> Option<&str> {
        self.context
            .as_ref()?
            .file_path
            .as_deref()
            .filter(|p| !p.is_empty())
    }

    /// Followed to an iteration, `threadContext` is where the thread
    /// is there, and that is what shows. One that came back with no
    /// place there still has the one it was made at, which keeps it
    /// on the diff rather than nowhere.
    fn place(&mut self) {
        if !self.context.as_ref().is_some_and(ThreadContext::is_placed)
            && let Some(made_at) = self
                .pull_context
                .take()
                .and_then(|context| context.tracking_criteria)
                .map(TrackingCriteria::into_context)
                .filter(ThreadContext::is_placed)
        {
            self.context = Some(made_at);
        }
    }

    fn into_line_comments(mut self) -> Vec<LineComment> {
        self.place();
        let Some(path) = self
            .file_path()
            .map(|p| p.trim_start_matches('/').to_owned())
        else {
            return Vec::new();
        };
        let context = self.context.as_ref();
        let start = context.and_then(|c| c.right_file_start).map(|p| p.line);
        let end = context.and_then(|c| c.right_file_end).map(|p| p.line);
        let line = end.or(start);
        let start_line = start.filter(|s| Some(*s) != line);
        let (old_start, old_end) = if line.is_none() {
            (
                context.and_then(|c| c.left_file_start).map(|p| p.line),
                context.and_then(|c| c.left_file_end).map(|p| p.line),
            )
        } else {
            (None, None)
        };
        let old_line = old_end.or(old_start);
        let old_start_line = old_start.filter(|s| Some(*s) != old_line);
        let resolved = matches!(
            self.status.as_deref(),
            Some("fixed" | "wontFix" | "closed" | "byDesign")
        );
        let thread = self.id.to_string();
        self.comments
            .into_iter()
            .filter(ThreadComment::is_text)
            .map(|comment| LineComment {
                path: path.clone(),
                line,
                old_line,
                start_line,
                old_start_line,
                comment: comment.into_comment(self.id),
                thread: thread.clone(),
                resolved,
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct Iteration {
    id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IterationChanges {
    #[serde(default)]
    change_entries: Vec<Change>,
    /// Where the next page starts; 0 or left out on the last.
    #[serde(default)]
    next_skip: usize,
    /// How many the next page would hold; 0 or left out on the last.
    #[serde(default)]
    next_top: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeItem {
    path: Option<String>,
    /// The file's blob after the change.
    object_id: Option<String>,
    /// Its blob before, at the commit the two branches share.
    original_object_id: Option<String>,
    /// `blob` for a file; a folder or a submodule has no lines.
    git_object_type: Option<String>,
    #[serde(default)]
    is_folder: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    item: Option<ChangeItem>,
    #[serde(rename = "changeType", default)]
    kind: String,
    original_path: Option<String>,
    /// What the file's change goes by through the pull request's
    /// iterations: a thread on it names this to be followed.
    #[serde(rename = "changeTrackingId")]
    tracking_id: Option<u64>,
}

impl Change {
    /// Whether the entry lists as a file: see [`Self::into_changed_file`].
    fn is_listed(&self) -> bool {
        self.item.as_ref().is_some_and(|item| item.path.is_some())
    }

    /// The file as it is listed, and the blobs its lines are made from.
    fn into_changed_file(self) -> Option<(ChangedFile, diff::Sides)> {
        let item = self.item?;
        let path = item.path?.trim_start_matches('/').to_owned();
        // `changeType` can name several changes, such as "edit, rename".
        let kinds: Vec<&str> = self.kind.split(',').map(str::trim).collect();
        let change = if kinds.contains(&"add") {
            FileChange::Added
        } else if kinds.contains(&"delete") {
            FileChange::Removed
        } else if kinds.contains(&"rename") {
            FileChange::Renamed
        } else {
            FileChange::Modified
        };
        let is_file = !item.is_folder
            && item
                .git_object_type
                .as_deref()
                .is_none_or(|kind| kind.eq_ignore_ascii_case("blob"));
        let id = |id: Option<String>| id.filter(|id| is_file && !id.is_empty());
        let sides = match change {
            FileChange::Added => diff::Sides {
                old: None,
                new: id(item.object_id),
            },
            // A deleted file's one blob is the one it had.
            FileChange::Removed => diff::Sides {
                old: id(item.original_object_id.or(item.object_id)),
                new: None,
            },
            // Without the blob before there is nothing to tell the
            // changed lines by.
            FileChange::Modified | FileChange::Renamed => {
                match (id(item.original_object_id), id(item.object_id)) {
                    (Some(old), Some(new)) => diff::Sides {
                        old: Some(old),
                        new: Some(new),
                    },
                    _ => diff::Sides {
                        old: None,
                        new: None,
                    },
                }
            }
        };
        Some((
            ChangedFile {
                old_path: self
                    .original_path
                    .map(|p| p.trim_start_matches('/').to_owned())
                    .filter(|_| change == FileChange::Renamed),
                path,
                change,
                additions: 0,
                deletions: 0,
                patch: None,
            },
            sides,
        ))
    }
}

#[derive(Default, Deserialize)]
struct GitUserDate {
    name: Option<String>,
    date: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitRef {
    commit_id: String,
    author: Option<GitUserDate>,
    comment: Option<String>,
}

#[derive(Deserialize)]
struct Definition {
    id: u64,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Href {
    href: String,
}

#[derive(Deserialize)]
struct BuildLinks {
    web: Option<Href>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Build {
    id: u64,
    #[serde(rename = "buildNumber")]
    number: Option<String>,
    #[serde(default)]
    status: String,
    result: Option<String>,
    queue_time: Option<String>,
    finish_time: Option<String>,
    source_branch: Option<String>,
    source_version: Option<String>,
    definition: Option<Definition>,
    reason: Option<String>,
    requested_for: Option<IdentityRef>,
    #[serde(default)]
    trigger_info: std::collections::HashMap<String, String>,
    #[serde(rename = "_links")]
    links: Option<BuildLinks>,
}

impl Build {
    /// Whether it was made for pull request `number` as it is at head
    /// commit `sha`. A build of the pull request's merge says which
    /// head it merged (`pr.sourceSha`); one that doesn't say is taken
    /// to be of the head it has now, being the latest of its pipeline.
    /// A build of the head commit itself is the pull request's only
    /// when a pull request is why it ran.
    fn is_of_pull(&self, number: u64, sha: &str) -> bool {
        let merge = format!("refs/pull/{number}/merge");
        let for_pull = self.reason.as_deref() == Some("pullRequest");
        if let Some(of) = self.trigger_info.get("pr.number")
            && of.parse() != Ok(number)
        {
            return false;
        }
        match self.trigger_info.get("pr.sourceSha") {
            Some(head) => {
                (for_pull || self.source_branch.as_deref() == Some(&merge))
                    && !head.is_empty()
                    && head.eq_ignore_ascii_case(sha)
            }
            None if self.source_branch.as_deref() == Some(&merge) => true,
            None => for_pull && self.source_version.as_deref() == Some(sha),
        }
    }

    fn name(&self) -> String {
        self.definition
            .as_ref()
            .and_then(|d| d.name.clone())
            .unwrap_or_else(|| "Pipeline".to_owned())
    }

    /// `home` is the repository's web page.
    fn web_url(&self, home: &str) -> String {
        self.links
            .as_ref()
            .and_then(|l| l.web.as_ref())
            .map_or_else(
                || {
                    let project = home.split("/_git/").next().unwrap_or_default();
                    format!("{project}/_build/results?buildId={}", self.id)
                },
                |w| w.href.clone(),
            )
    }

    fn into_run(self, home: &str) -> CiRun {
        CiRun {
            awaiting_approval: false,
            id: self.id,
            name: self.name(),
            url: self.web_url(home),
            title: self
                .trigger_info
                .get("ci.message")
                .map(|m| commit_title(m))
                .filter(|m| !m.is_empty())
                .or(self.number)
                .unwrap_or_default(),
            branch: self.source_branch.as_deref().map_or_default(strip_heads),
            sha: self.source_version.unwrap_or_default(),
            event: self.reason.unwrap_or_default(),
            state: build_state(&self.status, self.result.as_deref()),
            created_at: self.queue_time.unwrap_or_default(),
            actor: self.requested_for.and_then(|p| p.display_name),
        }
    }
}

/// A build's artifact (`_apis/build/builds/{id}/artifacts`).
#[derive(Deserialize)]
struct BuildArtifact {
    id: Option<u64>,
    #[serde(default)]
    name: String,
    resource: Option<ArtifactResource>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactResource {
    download_url: Option<String>,
    /// Such as `artifactsize`, in bytes as a string.
    #[serde(default)]
    properties: std::collections::HashMap<String, serde_json::Value>,
}

/// The host of an address, for saying where it points.
fn url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty())
}

#[derive(Deserialize)]
struct StatusContext {
    name: Option<String>,
    genre: Option<String>,
}

/// A status another service posted to a pull request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullStatus {
    #[serde(default)]
    id: u64,
    state: Option<String>,
    context: Option<StatusContext>,
    target_url: Option<String>,
}

impl PullStatus {
    /// `genre/name`, as Azure DevOps shows it, or just the name.
    fn name(&self) -> Option<String> {
        let context = self.context.as_ref()?;
        let name = context.name.as_deref().filter(|n| !n.is_empty())?;
        Some(match context.genre.as_deref().filter(|g| !g.is_empty()) {
            Some(genre) => format!("{genre}/{name}"),
            None => name.to_owned(),
        })
    }
}

#[derive(Deserialize)]
struct LogRef {
    id: u64,
}

#[derive(Deserialize)]
struct TimelineRecord {
    #[serde(default)]
    id: Option<String>,
    #[serde(rename = "parentId", default)]
    parent_id: Option<String>,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    name: String,
    state: Option<String>,
    result: Option<String>,
    log: Option<LogRef>,
    order: Option<i64>,
}

#[derive(Deserialize)]
struct Timeline {
    #[serde(default)]
    records: Vec<TimelineRecord>,
}

/// The name of the stage a timeline record is in, through its parents;
/// empty when it isn't in one.
fn stage_of(records: &[TimelineRecord], record: &TimelineRecord) -> String {
    let mut parent = record.parent_id.as_deref();
    // A timeline is shallow; the bound only guards against a cycle.
    for _ in 0..8 {
        let Some(found) =
            parent.and_then(|id| records.iter().find(|r| r.id.as_deref() == Some(id)))
        else {
            break;
        };
        if found.kind == "Stage" {
            return found.name.clone();
        }
        parent = found.parent_id.as_deref();
    }
    String::new()
}

/// An approval check (`_apis/pipelines/approvals`).
#[derive(Deserialize)]
struct Approval {
    id: String,
    status: Option<String>,
    /// This account's permissions on it, such as `view, update`.
    permissions: Option<String>,
    #[serde(default)]
    steps: Vec<ApprovalStep>,
    /// The pipeline it is for, whose `owner` is the run, where Azure
    /// says.
    #[serde(default)]
    pipeline: Option<serde_json::Value>,
}

impl Approval {
    /// The id of the run it holds up, where Azure says.
    fn run(&self) -> Option<u64> {
        self.pipeline.as_ref()?.pointer("/owner/id")?.as_u64()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalStep {
    assigned_approver: Option<Approver>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approver {
    display_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_goes_only_to_azure_devops_hosts() {
        let cloud = Instance::parse("dev.azure.com/fabrikam").unwrap();
        for url in [
            "https://dev.azure.com/fabrikam/_apis/x",
            "https://DEV.azure.com:443/x",
            "https://fabrikam.visualstudio.com/x",
            "https://artprodcus3.artifacts.visualstudio.com/x?format=zip",
        ] {
            assert!(cloud.serves_downloads(url), "{url}");
        }
        for url in [
            "http://dev.azure.com/x",
            "https://evilvisualstudio.com/x",
            "https://visualstudio.com.evil.example/x",
            "https://dev.azure.com.evil.example/x",
            "https://dev.azure.com@evil.example/x",
            "https://evil.example\\.visualstudio.com/x",
            "https://evil.example\\@dev.azure.com/x",
            "https://evil.example\t.visualstudio.com/x",
            "https://evil.example%2f.visualstudio.com/x",
            "https://a.visualstudio.com:8443/x",
            "https://[::1].visualstudio.com/x",
            "//dev.azure.com/x",
            "",
        ] {
            assert!(!cloud.serves_downloads(url), "{url}");
        }
        let server = Instance::parse("https://tfs.example.com/tfs/DefaultCollection").unwrap();
        assert!(server.serves_downloads("https://tfs.example.com/tfs/x"));
        assert!(server.serves_downloads("https://tfs.example.com:443/tfs/x"));
        for url in [
            "https://dev.azure.com/x",
            "https://tfs.example.com:8443/x",
            "https://tfs.example.com.evil.example/x",
            "https://evil.example\\tfs.example.com/x",
            "http://tfs.example.com/x",
        ] {
            assert!(!server.serves_downloads(url), "{url}");
        }
    }

    #[test]
    fn reads_the_organization() {
        for text in [
            "dev.azure.com/fabrikam",
            "https://dev.azure.com/Fabrikam/Fiber/_git/app",
            "fabrikam.visualstudio.com",
            "https://ada@dev.azure.com/fabrikam/",
            "fabrikam",
        ] {
            assert_eq!(organization(text).as_deref(), Some("fabrikam"), "{text}");
        }
        assert_eq!(organization("dev.azure.com"), None);
        assert_eq!(organization("dev.azure.com/"), None);
        assert_eq!(organization("github.com"), None);
        assert_eq!(organization("dev.azure.com/_apis"), None);
        assert_eq!(organization("dev.azure.com/fab?x=1"), None);
        assert_eq!(organization("app.vssps.visualstudio.com"), None);
    }

    #[test]
    fn reads_a_server_collection_url() {
        let server = |base: &str, host: &str, org: Option<&str>| Instance {
            base: base.to_owned(),
            host: host.to_owned(),
            organization: org.map(str::to_owned),
        };
        let fabrikam = server(
            "https://tfs.fabrikam.example/tfs",
            "tfs.fabrikam.example",
            Some("DefaultCollection"),
        );
        for text in [
            "https://tfs.fabrikam.example/tfs/DefaultCollection",
            "tfs.fabrikam.example/tfs/DefaultCollection/",
            "https://ada@TFS.Fabrikam.example:443/tfs/DefaultCollection/_settings/tokens",
        ] {
            assert_eq!(Instance::parse(text).as_ref(), Some(&fabrikam), "{text}");
        }
        assert_eq!(
            fabrikam.api_url().as_deref(),
            Some("https://tfs.fabrikam.example/tfs/DefaultCollection")
        );
        assert!(fabrikam.is_server());
        // No virtual directory, a port, and a name with a space.
        let devops = Instance::parse("devops.example.com:8443/Default%20Collection").unwrap();
        assert_eq!(
            devops,
            server(
                "https://devops.example.com:8443",
                "devops.example.com:8443",
                Some("Default Collection")
            )
        );
        assert_eq!(
            devops.api_url().as_deref(),
            Some("https://devops.example.com:8443/Default%20Collection")
        );
        assert_eq!(
            collection("https://devops.example.com:8443/Default%20Collection").as_deref(),
            Some("Default Collection")
        );
        // Just the server: no collection yet.
        assert_eq!(
            Instance::parse("https://tfs.fabrikam.example"),
            Some(server(
                "https://tfs.fabrikam.example",
                "tfs.fabrikam.example",
                None
            ))
        );
        // Azure DevOps Services stays itself.
        assert_eq!(
            Instance::parse("https://dev.azure.com/fabrikam"),
            Some(Instance::cloud(Some("fabrikam".to_owned())))
        );
        assert!(!Instance::parse("dev.azure.com/").unwrap().is_server());
        assert_eq!(
            collection("https://dev.azure.com/fabrikam").as_deref(),
            Some("fabrikam")
        );
        // Not a collection URL: plain HTTP, another scheme, a repository's
        // address, a query, or names a collection can't have.
        for text in [
            "http://tfs.fabrikam.example/tfs/DefaultCollection",
            "ftp://tfs.fabrikam.example/tfs/DefaultCollection",
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app",
            "https://tfs.fabrikam.example/tfs/DefaultCollection?x=1",
            "https://tfs.fabrikam.example/tfs/Default$Collection",
            "https://tfs.fabrikam.example/tfs/..",
            "https://tfs.fabrikam.example:http/tfs/DefaultCollection",
            "https://tfs_fabrikam.example/tfs/DefaultCollection",
            "https:///tfs/DefaultCollection",
        ] {
            assert_eq!(Instance::parse(text), None, "{text}");
        }
    }

    #[test]
    fn reads_a_server_remote_only_in_its_collection() {
        let tfs = Instance::parse("https://tfs.fabrikam.example/tfs/DefaultCollection").unwrap();
        for url in [
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber%20Cloud/_git/app",
            "https://ada@tfs.fabrikam.example/tfs/defaultcollection/Fiber%20Cloud/_git/app.git",
            "https://tfs.fabrikam.example:8443/tfs/DefaultCollection/Fiber%20Cloud/_git/app",
            "ssh://tfs.fabrikam.example:22/tfs/DefaultCollection/Fiber%20Cloud/_git/app",
            "ssh://tfs.fabrikam.example:22/DefaultCollection/Fiber%20Cloud/_git/app",
        ] {
            assert_eq!(
                tfs.repository(url).as_deref(),
                Some("DefaultCollection/Fiber Cloud/app"),
                "{url}"
            );
        }
        // A project's default repository, named like it.
        assert_eq!(
            tfs.repository("https://tfs.fabrikam.example/tfs/DefaultCollection/_git/Fiber")
                .as_deref(),
            Some("DefaultCollection/Fiber/Fiber")
        );
        for url in [
            "https://tfs.fabrikam.example/tfs/OtherCollection/Fiber/_git/app",
            "https://evil.example/tfs/DefaultCollection/Fiber/_git/app",
            "https://tfs.fabrikam.example.evil.example/tfs/DefaultCollection/Fiber/_git/app",
            "https://tfs.fabrikam.example/other/DefaultCollection/Fiber/_git/app",
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/_git/app/extra",
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber/app",
            "https://dev.azure.com/DefaultCollection/Fiber/_git/app",
        ] {
            assert_eq!(tfs.repository(url), None, "{url}");
        }
        // Azure DevOps Services' remotes are read without an account.
        let cloud = Instance::parse("dev.azure.com/fabrikam").unwrap();
        assert_eq!(
            cloud.repository("https://dev.azure.com/fabrikam/Fiber/_git/app"),
            None
        );
        assert_eq!(
            tfs.web_home("DefaultCollection/Fiber Cloud/app"),
            "https://tfs.fabrikam.example/tfs/DefaultCollection/Fiber%20Cloud/_git/app"
        );
    }

    #[test]
    fn caps_the_rest_version() {
        assert_eq!(
            capped("https://x/_apis/git/repositories?api-version=7.1", (6, 0)),
            "https://x/_apis/git/repositories?api-version=6.0"
        );
        assert_eq!(
            capped("https://x/a?api-version=7.1-preview.4&b=1", (7, 0)),
            "https://x/a?api-version=7.0-preview&b=1"
        );
        // Older than the cap, or no version: unchanged.
        assert_eq!(
            capped("https://x/a?api-version=5.0", (6, 0)),
            "https://x/a?api-version=5.0"
        );
        assert_eq!(
            capped("https://x/connectionData", (6, 0)),
            "https://x/connectionData"
        );
        assert_eq!(
            as_preview("https://x/a?api-version=6.0&b=1").as_deref(),
            Some("https://x/a?api-version=6.0-preview&b=1")
        );
        assert_eq!(as_preview("https://x/a?api-version=6.0-preview"), None);
        let refusal = |status: u16, body: &str| {
            version_refusal(&Response {
                status,
                headers: Vec::new(),
                body: body.as_bytes().to_vec(),
            })
        };
        assert!(matches!(
            refusal(
                400,
                r#"{"message":"The requested REST API version of 7.1 is out of range for this server. The latest REST API version this server supports is 6.0.","typeKey":"VssVersionOutOfRangeException"}"#
            ),
            Some(VersionRefusal::OutOfRange(Some((6, 0))))
        ));
        assert!(matches!(
            refusal(
                400,
                r#"{"message":"The requested version \"6.0\" of the resource is under preview. The -preview flag must be supplied in the api-version for such requests. For example: \"6.0-preview\"","typeKey":"VssInvalidPreviewVersionException"}"#
            ),
            Some(VersionRefusal::PreviewOnly)
        ));
        assert!(
            refusal(
                400,
                r#"{"message":"TF401019: The Git repository does not exist."}"#
            )
            .is_none()
        );
        assert!(refusal(404, r#"{"typeKey":"VssVersionOutOfRangeException"}"#).is_none());
    }

    #[test]
    fn names_the_web_home() {
        assert_eq!(
            web_home("fabrikam/Fiber Cloud/app"),
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app"
        );
        assert!(parts("fabrikam/app").is_err());
    }

    #[test]
    fn completion_options_keep_delete_branch_unless_chosen() {
        let current = || Some(serde_json::json!({ "deleteSourceBranch": true }));
        let mut options = MergeOptions::new(crate::MergeMethod::Merge);
        let kept = collaboration::completion_options(current(), &options, true);
        assert_eq!(kept["deleteSourceBranch"], true);
        options.delete_branch = Some(false);
        let unticked = collaboration::completion_options(current(), &options, false);
        assert_eq!(unticked["deleteSourceBranch"], false);
        // Never a fork's branch.
        options.delete_branch = Some(true);
        let fork = collaboration::completion_options(None, &options, true);
        assert_eq!(fork["deleteSourceBranch"], false);
    }
}
