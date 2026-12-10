//! GitHub and GitHub Enterprise Server: OAuth device flow and REST v3.

use std::fmt::Write as _;

use serde::Deserialize;
use serde_json::json;

use crate::{
    Account, AnnotationLevel, AssetUpload, BoxFuture, Capabilities, ChangedFile, ChangedFiles,
    Check, CheckState, CiAnnotation, CiArtifact, CiRun, Comment, DraftComment, Error, EventKind,
    FileBody, FileChange, FileViews, HttpClient, InvolvedPull, Involvement, Issue, ItemEdit,
    ItemKind, ItemQuery, ItemState, KeyUse, Label, LastReview, LineComment, LineTarget,
    MergeMethod, MergeOptions, Milestone, NewIssue, NewPullRequest, NewRelease, NewRepository,
    Notification, NotificationPoll, NotificationSubject, Page, PendingApproval, Person, Provider,
    ProviderKind, PullCommit, PullCommits, PullRequest, REACTIONS, Reaction, Release, ReleaseAsset,
    ReleaseEdit, RemoteRepository, RepositoryQuery, RepositoryScope, Request, Response, Result,
    ReviewState, Reviewer, ReviewerStatus, RunInputs, StateFilter, TimelineEvent, Verdict,
    Workflow, form_encode, path_on_host, percent_encode,
    token::{self, Expiry, TokenInfo, TokenKind},
    types::{image_bytes, image_request},
    url_on_host,
};

/// The most inputs a `workflow_dispatch` takes.
const MAX_DISPATCH_INPUTS: usize = 25;

mod readiness;
mod search;

const PER_PAGE: u32 = 50;
/// The most failed jobs of one run whose annotations are read.
const MAX_ANNOTATED_JOBS: usize = 20;
/// How many starred pages of 100 one search reads before showing none.
const STARRED_PAGES: u32 = 10;
/// The most pages of one long list that are read, at 100 a page.
const MAX_PAGES: usize = 10;
/// How many of a pull request's changed files GitHub lists at most.
const MOST_FILES: usize = 3000;
/// Pages of 50 read of the whole inbox: the newest 200.
const MAX_NOTIFICATION_PAGES: usize = 4;
/// The scopes Bonsai asks for: private repositories and organization lists.
pub const SCOPES: &str = "repo read:org";

pub struct GitHub<C> {
    client: C,
    /// `github.com`, or an Enterprise Server host.
    host: String,
    api: String,
}

impl<C: HttpClient> GitHub<C> {
    /// github.com.
    pub fn new(client: C) -> Self {
        Self {
            client,
            host: "github.com".to_owned(),
            api: "https://api.github.com".to_owned(),
        }
    }

    /// A GitHub Enterprise Server host, such as `github.example.com`.
    pub fn enterprise(client: C, host: &str) -> Self {
        let host = host.trim_end_matches('/').to_ascii_lowercase();
        Self {
            client,
            api: format!("https://{host}/api/v3"),
            host,
        }
    }

    fn authorize(request: Request, token: Option<&str>) -> Request {
        let mut request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "Bonsai");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        request
    }

    /// Like [`Self::send`], but writes the body to `dest`.
    async fn download(&self, request: Request, token: &str, dest: &std::path::Path) -> Result<()> {
        let response = self
            .client
            .download(Self::authorize(request, Some(token)), dest)
            .await
            .map_err(|message| Error::Network {
                host: self.host.clone(),
                message,
            })?;
        if response.is_success() {
            Ok(())
        } else if response.status == 410 {
            Err(Error::Rejected(
                "This artifact has expired, so GitHub no longer has it.".into(),
            ))
        } else {
            Err(self.error(&response))
        }
    }

    async fn send(&self, request: Request, token: Option<&str>) -> Result<Response> {
        let request = Self::authorize(request, token);
        // A file body, such as a release asset, streams from disk.
        let sent = if request.file.is_some() {
            self.client.upload(request)
        } else {
            self.client.send(request)
        };
        let response = sent.await.map_err(|message| Error::Network {
            host: self.host.clone(),
            message,
        })?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(self.error(&response))
        }
    }

    /// Every page of a list from `first`, following `Link: rel="next"` for
    /// up to [`MAX_PAGES`] pages, and only while it stays on this account's
    /// API, so the token never goes to another host.
    async fn pages(&self, token: &str, first: String) -> Result<Vec<Response>> {
        let mut pages = Vec::new();
        let mut url = Some(first);
        while let Some(next) = url.take() {
            let response = self.send(Request::get(next), Some(token)).await?;
            url = response
                .header("link")
                .and_then(next_link)
                .filter(|next| next.starts_with(&format!("{}/", self.api)));
            pages.push(response);
            if pages.len() == MAX_PAGES {
                break;
            }
        }
        Ok(pages)
    }

    /// An oldest-first list from `first`, read a page at a time: see
    /// [`crate::http::newest_pages`].
    async fn newest_pages<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        first: String,
    ) -> Result<Vec<T>> {
        Ok(self.newest_pages_and_more(token, first).await?.0)
    }

    /// [`Self::newest_pages`], and whether the list holds more than was
    /// read of it.
    async fn newest_pages_and_more<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        first: String,
    ) -> Result<(Vec<T>, bool)> {
        let prefix = format!("{}/", self.api);
        let (pages, more) = crate::http::newest_pages_and_more(first, &prefix, MAX_PAGES, |url| {
            self.send(Request::get(url), Some(token))
        })
        .await?;
        let mut items = Vec::new();
        for page in pages {
            items.extend(self.parse::<Vec<T>>(&page.body)?);
        }
        Ok((items, more))
    }

    fn error(&self, response: &Response) -> Error {
        let message = serde_json::from_slice::<ErrorBody>(&response.body).ok();
        let remaining = response.header("x-ratelimit-remaining");
        match response.status {
            401 => Error::Unauthorized(self.host.clone()),
            // `Retry-After` first: a 429 with requests left is a limit on
            // bursts, over long before the hour's quota resets.
            403 | 429 if remaining == Some("0") || response.status == 429 => Error::RateLimited(
                "GitHub".to_owned(),
                crate::http::retry_at(
                    response,
                    (remaining == Some("0")).then_some("x-ratelimit-reset"),
                    token::now(),
                ),
            ),
            // A secondary rate limit is a 403 with requests still left: it
            // says when to retry, or says so in words. Never a missing scope.
            403 if response.header("retry-after").is_some()
                || message.as_ref().is_some_and(|body| {
                    let text = body.message.to_ascii_lowercase();
                    text.contains("rate limit") || text.contains("abuse detection")
                }) =>
            {
                Error::RateLimited(
                    "GitHub".to_owned(),
                    crate::http::retry_at(response, None, token::now()),
                )
            }
            403 if response.header("x-github-sso").is_some() => Error::SsoRequired {
                host: self.host.clone(),
                url: response.header("x-github-sso").and_then(sso_url),
            },
            403 if missing_scopes(response).is_some() => Error::MissingScope {
                host: self.host.clone(),
                scopes: missing_scopes(response).unwrap_or_default(),
            },
            403 if message
                .as_ref()
                .is_some_and(|body| body.message.starts_with("Resource not accessible"))
                && response
                    .header("x-accepted-github-permissions")
                    .is_some_and(|p| !p.trim().is_empty()) =>
            {
                Error::MissingPermission {
                    host: self.host.clone(),
                    permissions: response
                        .header("x-accepted-github-permissions")
                        .map_or_default(permission_words),
                }
            }
            404 => Error::NotFound,
            // 405 is how GitHub refuses a merge, with why: the pull
            // request isn't mergeable, or a rule on its base isn't met.
            403 | 405 | 422 => match message {
                Some(body) => Error::Rejected(body.describe()),
                None => self.status(response.status),
            },
            status => self.status(status),
        }
    }

    fn status(&self, status: u16) -> Error {
        Error::Status {
            host: self.host.clone(),
            status,
        }
    }

    fn parse<'de, T: Deserialize<'de>>(&self, body: &'de [u8]) -> Result<T> {
        serde_json::from_slice(body).map_err(|error| Error::Parse {
            host: self.host.clone(),
            message: error.to_string(),
        })
    }

    fn web(&self) -> String {
        format!("https://{}", self.host)
    }

    /// A notification thread, about `full_name` when it's known already.
    fn thread_notification(&self, thread: ThreadBody, full_name: Option<&str>) -> Notification {
        let last = thread
            .subject
            .url
            .as_deref()
            .and_then(|url| url.rsplit('/').next())
            .map(str::to_owned);
        let number = last.as_deref().and_then(|last| last.parse().ok());
        let full_name = thread
            .repository
            .as_ref()
            .map(|repository| repository.full_name.clone())
            .or_else(|| full_name.map(str::to_owned));
        let repo = thread
            .repository
            .as_ref()
            .and_then(|repository| repository.html_url.clone())
            .or_else(|| {
                full_name
                    .as_ref()
                    .map(|name| format!("{}/{name}", self.web()))
            });
        let (subject, web_url) = match thread.subject.kind.as_str() {
            "PullRequest" => (
                NotificationSubject::PullRequest,
                repo.as_ref()
                    .zip(number)
                    .map(|(repo, n)| format!("{repo}/pull/{n}")),
            ),
            "Issue" => (
                NotificationSubject::Issue,
                repo.as_ref()
                    .zip(number)
                    .map(|(repo, n)| format!("{repo}/issues/{n}")),
            ),
            "Release" => (
                NotificationSubject::Release,
                repo.as_ref().map(|repo| format!("{repo}/releases")),
            ),
            "Commit" => (
                NotificationSubject::Commit,
                repo.as_ref()
                    .zip(last)
                    .map(|(repo, sha)| format!("{repo}/commit/{sha}")),
            ),
            _ => (NotificationSubject::Other, repo.clone()),
        };
        let number = match subject {
            NotificationSubject::PullRequest | NotificationSubject::Issue => number,
            _ => None,
        };
        Notification {
            id: thread.id,
            title: thread.subject.title,
            subject,
            number,
            reason: crate::types::reason_text(&thread.reason),
            web_url,
            updated_at: thread.updated_at,
            repository: full_name,
            repository_url: repo,
        }
    }

    /// Starts the device flow: show [`DeviceCode::user_code`] and open
    /// [`DeviceCode::verification_uri`], then [`Self::poll_device`] every
    /// `interval` seconds.
    pub async fn start_device_flow(&self, client_id: &str) -> Result<DeviceCode> {
        let body = form_encode(&[("client_id", client_id), ("scope", SCOPES)]);
        let response = self
            .send(
                Request::post(format!("{}/login/device/code", self.web()), body)
                    .header("Content-Type", "application/x-www-form-urlencoded"),
                None,
            )
            .await?;
        self.parse(&response.body)
    }

    pub async fn poll_device(&self, client_id: &str, device_code: &str) -> Result<DevicePoll> {
        let body = form_encode(&[
            ("client_id", client_id),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ]);
        let response = self
            .send(
                Request::post(format!("{}/login/oauth/access_token", self.web()), body)
                    .header("Content-Type", "application/x-www-form-urlencoded"),
                None,
            )
            .await?;
        let poll: TokenResponse = self.parse(&response.body)?;
        Ok(match (poll.access_token, poll.error.as_deref()) {
            (Some(token), _) => DevicePoll::Token(token),
            (None, Some("authorization_pending")) => DevicePoll::Pending,
            (None, Some("slow_down")) => DevicePoll::SlowDown(poll.interval.unwrap_or(10)),
            (None, Some("expired_token")) => DevicePoll::Expired,
            (None, Some("access_denied")) => DevicePoll::Denied,
            (None, _) => {
                return Err(Error::Rejected(poll.error_description.unwrap_or_else(
                    || "GitHub did not finish the sign-in.".to_owned(),
                )));
            }
        })
    }

    async fn list(
        &self,
        token: &str,
        scope: &RepositoryScope,
        query: &RepositoryQuery,
    ) -> Result<Page<RemoteRepository>> {
        let search = query.search.trim();
        let url = if let Some(cursor) = &query.cursor {
            // Cursors are the API's own next-page links, on this host only.
            if !cursor.starts_with(&format!("{}/", self.api)) {
                return Err(Error::Rejected(
                    "That page link is not from GitHub.".to_owned(),
                ));
            }
            cursor.clone()
        } else {
            match scope {
                RepositoryScope::Mine if search.is_empty() => format!(
                    "{}/user/repos?per_page={PER_PAGE}&sort=updated&affiliation=owner,collaborator,organization_member",
                    self.api
                ),
                RepositoryScope::Mine => {
                    // Search the account's repositories and its organizations'.
                    let user = self.current_user(token).await?;
                    let mut q = format!(
                        "{search} in:name,description fork:true user:{}",
                        user.username
                    );
                    for org in self.organizations(token).await? {
                        let _ = write!(q, " org:{org}");
                    }
                    self.search_url(&q, "&sort=updated")
                }
                // The starred list can't be searched: each page is filtered
                // below instead, so ask for full pages.
                RepositoryScope::Starred => format!("{}/user/starred?per_page=100", self.api),
                RepositoryScope::Everywhere if search.is_empty() => {
                    return Ok(Page {
                        items: Vec::new(),
                        next: None,
                    });
                }
                // Best match first, as github.com's own search sorts.
                RepositoryScope::Everywhere => self.search_url(search, ""),
                RepositoryScope::Organization(org) if search.is_empty() => format!(
                    "{}/orgs/{}/repos?per_page={PER_PAGE}&sort=updated",
                    self.api,
                    percent_encode(org)
                ),
                RepositoryScope::Organization(org) => self.search_url(
                    &format!("{search} in:name,description fork:true org:{org}"),
                    "&sort=updated",
                ),
            }
        };
        let is_search = url.starts_with(&format!("{}/search/", self.api));
        let filter = (url.starts_with(&format!("{}/user/starred", self.api)) && !search.is_empty())
            .then(|| search.to_lowercase());
        let mut url = url;
        let mut pages = 0;
        loop {
            let response = self.send(Request::get(url), Some(token)).await?;
            let mut items: Vec<Repo> = if is_search {
                self.parse::<SearchResults>(&response.body)?.items
            } else {
                self.parse(&response.body)?
            };
            if let Some(filter) = &filter {
                items.retain(|repo| {
                    repo.full_name.to_lowercase().contains(filter)
                        || repo
                            .description
                            .as_deref()
                            .is_some_and(|d| d.to_lowercase().contains(filter))
                });
            }
            let next = response.header("link").and_then(next_link);
            pages += 1;
            // A starred page with no match isn't worth showing: read on, a
            // bounded way, while the link stays on this host.
            match next {
                Some(next)
                    if filter.is_some()
                        && items.is_empty()
                        && pages < STARRED_PAGES
                        && next.starts_with(&format!("{}/", self.api)) =>
                {
                    url = next;
                }
                next => {
                    return Ok(Page {
                        items: items.into_iter().map(Repo::into_remote).collect(),
                        next,
                    });
                }
            }
        }
    }

    /// `/search/repositories` for `q`, with `sort` (empty for best match).
    fn search_url(&self, q: &str, sort: &str) -> String {
        format!(
            "{}/search/repositories?per_page={PER_PAGE}{sort}&q={}",
            self.api,
            percent_encode(q)
        )
    }
}

impl<C: HttpClient> GitHub<C> {
    /// The GraphQL endpoint: `/graphql` beside the REST root, or
    /// `/api/graphql` on Enterprise Server.
    fn graphql_url(&self) -> String {
        match self.api.strip_suffix("/api/v3") {
            Some(host) => format!("{host}/api/graphql"),
            None => format!("{}/graphql", self.api),
        }
    }

    async fn graphql<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<T> {
        self.graphql_answer(token, query, variables)
            .await?
            .map_err(GraphQlError::into_error)
    }

    /// What GraphQL answered `query` with: its data, or the first error
    /// it gave. Errors before any answer (the network, HTTP) are the
    /// outer ones.
    async fn graphql_answer<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<std::result::Result<T, GraphQlError>> {
        let response = self
            .send(
                Request::post(
                    self.graphql_url(),
                    json!({ "query": query, "variables": variables }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
        let body: GraphQlResponse<T> = self.parse(&response.body)?;
        if let Some(error) = body.errors.and_then(|e| e.into_iter().next()) {
            return Ok(Err(error));
        }
        body.data.map(Ok).ok_or_else(|| Error::Parse {
            host: self.host.clone(),
            message: "GraphQL answered without data".to_owned(),
        })
    }

    /// A pull request's review threads: node id, whether resolved, and the
    /// REST id of the first comment. The inner error is GitHub refusing
    /// to say, on any page: the pull request or repository isn't there
    /// for this token (404, `NOT_FOUND`), or the token may not read
    /// threads (403, a missing scope or permission, `FORBIDDEN`). The
    /// outer one is anything else, such as the network's trouble, the
    /// host's, a rate limit, a sign-in that's refused or an answer that
    /// can't be read: nothing was said about the threads.
    async fn review_threads(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Result<Vec<ThreadInfo>>> {
        let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
        // A hundred at a time, as far as GitHub lists them: a thread past
        // the first page is as resolved, and as resolvable, as any.
        let query = "query($owner: String!, $name: String!, $number: Int!, $after: String) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { id isResolved comments(first: 1) { nodes { databaseId } } } } } } }";
        let mut threads = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let answer = self
                .graphql_answer::<ThreadsData>(
                    token,
                    query,
                    json!({ "owner": owner, "name": name, "number": number, "after": after }),
                )
                .await;
            let data = match answer {
                Ok(Ok(data)) => data,
                Ok(Err(error)) if error.withheld() => return Ok(Err(error.into_error())),
                Ok(Err(error)) => return Err(error.into_error()),
                Err(
                    error @ (Error::NotFound
                    | Error::MissingScope { .. }
                    | Error::MissingPermission { .. }
                    | Error::SsoRequired { .. }
                    | Error::Status { status: 403, .. }
                    // The REST answer to a 403 that says why.
                    | Error::Rejected(_)),
                ) => return Ok(Err(error)),
                Err(error) => return Err(error),
            };
            let Some(page) = data
                .repository
                .and_then(|r| r.pull_request)
                .map(|p| p.review_threads)
            else {
                break;
            };
            threads.extend(page.nodes.into_iter().map(|t| ThreadInfo {
                first_comment: t.comments.nodes.first().and_then(|c| c.database_id),
                id: t.id,
                resolved: t.is_resolved,
            }));
            after = page
                .page_info
                .filter(|info| info.has_next_page)
                .and_then(|info| info.end_cursor);
            if after.is_none() {
                break;
            }
        }
        Ok(Ok(threads))
    }

    /// Where a release's files go: its `upload_url` without the
    /// `{?name,label}` template, when that is on this host's upload server,
    /// or the documented address for its id. The token never goes to
    /// another host.
    fn upload_url(&self, full_name: &str, release: &Release) -> Result<String> {
        let uploads = if self.host == "github.com" {
            "https://uploads.github.com".to_owned()
        } else {
            format!("https://{}/api/uploads", self.host)
        };
        if let Some(url) = &release.upload_url {
            let url = url.split('{').next().unwrap_or_default();
            if url.starts_with(&format!("{uploads}/")) {
                return Ok(url.to_owned());
            }
        }
        let id = release
            .id
            .ok_or_else(|| Error::Rejected("This release has no id to attach files to.".into()))?;
        let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
        Ok(format!(
            "{uploads}/repos/{}/{}/releases/{id}/assets",
            percent_encode(owner),
            percent_encode(name)
        ))
    }

    /// The repository's page on the web, which the pages of its Actions
    /// runs are under.
    fn repo_home(&self, full_name: &str) -> String {
        format!("{}/{full_name}", self.web())
    }

    /// Every check run on a commit, `first` being the first page read:
    /// a matrix build can have more than a page holds, so the rest are
    /// read too, as long as pages bring more. `sha` is percent-encoded.
    async fn all_check_runs(
        &self,
        token: &str,
        repo: &str,
        sha: &str,
        first: CheckRuns,
    ) -> Result<Vec<CheckRun>> {
        let total = first.total_count;
        let mut runs = first.check_runs;
        let mut page = 1;
        while runs.len() < total && runs.len() == page * 100 && page < MAX_PAGES {
            page += 1;
            let response = self
                .send(
                    Request::get(format!(
                        "{repo}/commits/{sha}/check-runs?per_page=100&page={page}"
                    )),
                    Some(token),
                )
                .await?;
            let more: CheckRuns = self.parse(&response.body)?;
            if more.check_runs.is_empty() {
                break;
            }
            runs.extend(more.check_runs);
        }
        Ok(runs)
    }

    fn repo_url(&self, full_name: &str) -> Result<String> {
        let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
        Ok(format!(
            "{}/repos/{}/{}",
            self.api,
            percent_encode(owner),
            percent_encode(name)
        ))
    }

    /// The first page's URL, or the cursor, checked to be on this host.
    fn page_url(&self, first: String, cursor: Option<&String>) -> Result<String> {
        match cursor {
            Some(cursor) if cursor.starts_with(&format!("{}/", self.api)) => Ok(cursor.clone()),
            Some(_) => Err(Error::Rejected(
                "That page link is not from GitHub.".to_owned(),
            )),
            None => Ok(first),
        }
    }

    async fn list_pulls(
        &self,
        token: &str,
        full_name: &str,
        query: &ItemQuery,
    ) -> Result<Page<PullRequest>> {
        if let Some(search) = &query.search {
            return self.search_pulls(token, full_name, query, search).await;
        }
        let first = format!(
            "{}/pulls?state={}&sort=updated&direction=desc&per_page={PER_PAGE}",
            self.repo_url(full_name)?,
            state_param(query.state)
        );
        let url = self.page_url(first, query.cursor.as_ref())?;
        let response = self.send(Request::get(url), Some(token)).await?;
        let pulls: Vec<Pull> = self.parse(&response.body)?;
        Ok(Page {
            items: pulls
                .into_iter()
                .map(|pull| pull.into_pull_request(full_name))
                .collect(),
            next: response.header("link").and_then(next_link),
        })
    }

    async fn list_issues(
        &self,
        token: &str,
        full_name: &str,
        query: &ItemQuery,
    ) -> Result<Page<Issue>> {
        if let Some(search) = &query.search {
            return self.search_issues(token, full_name, query, search).await;
        }
        let first = format!(
            "{}/issues?state={}&sort=updated&direction=desc&per_page={PER_PAGE}",
            self.repo_url(full_name)?,
            state_param(query.state)
        );
        let url = self.page_url(first, query.cursor.as_ref())?;
        let response = self.send(Request::get(url), Some(token)).await?;
        let issues: Vec<IssueBody> = self.parse(&response.body)?;
        Ok(Page {
            // GitHub lists pull requests as issues too.
            items: issues
                .into_iter()
                .filter(|issue| issue.pull_request.is_none())
                .map(IssueBody::into_issue)
                .collect(),
            next: response.header("link").and_then(next_link),
        })
    }

    async fn open_pull(
        &self,
        token: &str,
        full_name: &str,
        new: &NewPullRequest,
    ) -> Result<PullRequest> {
        let body = json!({
            "title": new.title,
            "body": new.body,
            "head": new.qualified_head(),
            "base": new.base,
            "draft": new.draft,
        });
        let response = self
            .send(
                Request::post(
                    format!("{}/pulls", self.repo_url(full_name)?),
                    body.to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
        Ok(self
            .parse::<Pull>(&response.body)?
            .into_pull_request(full_name))
    }
}

impl<C: HttpClient> GitHub<C> {
    async fn list_comments(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Vec<Comment>> {
        // Issue comments are a pull request's conversation too.
        let url = format!(
            "{}/issues/{number}/comments?per_page=100",
            self.repo_url(full_name)?
        );
        let comments: Vec<CommentBody> = self.newest_pages(token, url).await?;
        Ok(comments
            .into_iter()
            .filter(|c| {
                c.user
                    .as_ref()
                    .is_none_or(|u| u.kind.as_deref() != Some("Bot"))
            })
            .map(CommentBody::into_comment)
            .collect())
    }

    /// The messages of pull request `number`'s reviews, as comments:
    /// those with words in them, bots' left out as their comments are.
    /// They have no id: a review's message isn't edited, deleted or
    /// reacted to as a comment is.
    async fn review_messages(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Vec<Comment>> {
        // As the reviewers' row asks, so both are one request.
        let url = format!(
            "{}/pulls/{number}/reviews?per_page=100",
            self.repo_url(full_name)?
        );
        let mut messages = Vec::new();
        for page in self.pages(token, url).await? {
            let reviews: Vec<ReviewMessage> = self.parse(&page.body)?;
            messages.extend(reviews.into_iter().filter_map(ReviewMessage::into_comment));
        }
        Ok(messages)
    }

    async fn post_comment(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        body: &str,
    ) -> Result<Comment> {
        let response = self
            .send(
                Request::post(
                    format!("{}/issues/{number}/comments", self.repo_url(full_name)?),
                    json!({ "body": body }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
        Ok(self.parse::<CommentBody>(&response.body)?.into_comment())
    }

    async fn update_state(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        open: bool,
    ) -> Result<()> {
        // The issues endpoint closes pull requests too.
        self.send(
            Request::patch(
                format!("{}/issues/{number}", self.repo_url(full_name)?),
                json!({ "state": if open { "open" } else { "closed" } }).to_string(),
            )
            .header("Content-Type", "application/json"),
            Some(token),
        )
        .await?;
        Ok(())
    }

    async fn merge(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        options: &MergeOptions,
    ) -> Result<Option<String>> {
        let method = match options.method {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        };
        let mut body = json!({ "merge_method": method });
        if options.writes_commit() {
            if let Some(title) = options.title.as_deref().filter(|t| !t.trim().is_empty()) {
                body["commit_title"] = json!(title.trim());
            }
            if let Some(message) = &options.message {
                body["commit_message"] = json!(message.trim());
            }
        }
        if let Some(sha) = &options.expected_head {
            body["sha"] = json!(sha);
        }
        // The branch to delete, read first: once merged, it is still the
        // pull request's head.
        let head = if options.delete_branch == Some(true) {
            Some(self.pull(token, full_name, number).await?)
        } else {
            None
        };
        let repo = self.repo_url(full_name)?;
        let merged = self
            .send(
                Request::put(format!("{repo}/pulls/{number}/merge"), body.to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await;
        match merged {
            // Only a head that moved answers 409 when `sha` is sent.
            Err(Error::Status { status: 409, .. }) if options.expected_head.is_some() => {
                return Err(Error::HeadMoved);
            }
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        // A fork's branch isn't this repository's to delete.
        let Some(pull) = head.filter(|p| p.head_fork.is_none() && !p.head.is_empty()) else {
            return Ok(None);
        };
        let kept = |why: &str| Some(format!("Merged, but {} wasn't deleted: {why}", pull.head));
        let branch = pull
            .head
            .split('/')
            .map(percent_encode)
            .collect::<Vec<_>>()
            .join("/");
        // The branch here must still be the one that merged: not one that
        // was pushed to since, nor this repository's branch of the same
        // name when the pull request came from a fork that is gone.
        let tip = match self
            .send(
                Request::get(format!("{repo}/git/ref/heads/{branch}")),
                Some(token),
            )
            .await
        {
            Ok(response) => self
                .parse::<serde_json::Value>(&response.body)
                .ok()
                .and_then(|r| r.pointer("/object/sha")?.as_str().map(str::to_owned)),
            // Already gone, as when the repository deletes merged
            // branches itself.
            Err(Error::NotFound) => return Ok(None),
            Err(error) => return Ok(kept(&error.to_string())),
        };
        let merged_head = options.expected_head.as_ref().or(pull.head_sha.as_ref());
        match (tip, merged_head) {
            (Some(tip), Some(head)) if tip.eq_ignore_ascii_case(head) => {}
            _ => return Ok(kept("it has commits that aren't in the merge.")),
        }
        // Deleting a branch through the API closes the open pull requests
        // that merge into it or from it, so it stays while there are any.
        let owner = full_name.split('/').next().unwrap_or_default();
        for filter in [
            format!("base={}", percent_encode(&pull.head)),
            format!("head={}", percent_encode(&format!("{owner}:{}", pull.head))),
        ] {
            let others = self
                .send(
                    Request::get(format!("{repo}/pulls?state=open&{filter}&per_page=1")),
                    Some(token),
                )
                .await
                .and_then(|response| self.parse::<Vec<serde_json::Value>>(&response.body));
            match others {
                Ok(others) if others.is_empty() => {}
                Ok(_) => return Ok(kept("other open pull requests use it.")),
                Err(error) => return Ok(kept(&error.to_string())),
            }
        }
        let deleted = self
            .send(
                Request::delete(format!("{repo}/git/refs/heads/{branch}")),
                Some(token),
            )
            .await;
        Ok(match deleted {
            Ok(_) | Err(Error::NotFound) => None,
            Err(Error::Rejected(why)) if why.contains("Reference does not exist") => None,
            Err(error) => kept(&error.to_string()),
        })
    }

    async fn open_issue(&self, token: &str, full_name: &str, new: &NewIssue) -> Result<Issue> {
        let response = self
            .send(
                Request::post(
                    format!("{}/issues", self.repo_url(full_name)?),
                    json!({ "title": new.title, "body": new.body }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
        Ok(self.parse::<IssueBody>(&response.body)?.into_issue())
    }
}

#[derive(Deserialize)]
struct ReleaseBody {
    #[serde(default)]
    id: Option<u64>,
    tag_name: String,
    name: Option<String>,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    author: Option<ReleaseAuthor>,
    #[serde(default)]
    assets: Vec<ReleaseAssetBody>,
    #[serde(default)]
    upload_url: Option<String>,
}

#[derive(Deserialize)]
struct ReleaseAuthor {
    login: String,
}

#[derive(Deserialize)]
struct ReleaseAssetBody {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    download_count: Option<u64>,
}

impl From<ReleaseBody> for Release {
    fn from(release: ReleaseBody) -> Self {
        Self {
            id: release.id,
            name: release
                .name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| release.tag_name.clone()),
            tag: release.tag_name,
            web_url: release.html_url,
            body: release.body.unwrap_or_default(),
            draft: release.draft,
            prerelease: release.prerelease,
            published_at: release.published_at.or(release.created_at),
            author: release.author.map(|author| author.login),
            assets: release.assets.into_iter().map(ReleaseAsset::from).collect(),
            upload_url: release.upload_url,
        }
    }
}

impl From<ReleaseAssetBody> for ReleaseAsset {
    fn from(asset: ReleaseAssetBody) -> Self {
        Self {
            name: asset.name,
            url: asset.browser_download_url,
            size: asset.size,
            downloads: asset.download_count,
        }
    }
}

#[derive(Deserialize)]
struct GeneratedNotes {
    body: String,
}

#[derive(Deserialize)]
struct CommentUser {
    login: String,
    avatar_url: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct CommentBody {
    #[serde(default)]
    id: u64,
    user: Option<CommentUser>,
    body: Option<String>,
    created_at: String,
    #[serde(default)]
    reactions: Option<serde_json::Map<String, serde_json::Value>>,
}

/// A review, for the message written with it.
#[derive(Deserialize)]
struct ReviewMessage {
    user: Option<CommentUser>,
    body: Option<String>,
    #[serde(default)]
    state: String,
    submitted_at: Option<String>,
}

impl ReviewMessage {
    /// The review's message as a comment; `None` for a review without
    /// words, a bot's, or one still being written.
    fn into_comment(self) -> Option<Comment> {
        let body = self.body.filter(|body| !body.trim().is_empty())?;
        if self.state == "PENDING" {
            return None;
        }
        let user = self.user?;
        if user.kind.as_deref() == Some("Bot") {
            return None;
        }
        Some(Comment {
            id: String::new(),
            author: Person {
                username: user.login,
                display_name: None,
                avatar_url: user.avatar_url,
            },
            body,
            created_at: self.submitted_at?,
            reactions: Vec::new(),
        })
    }
}

/// One person's reaction, as a comment's reaction list reports it.
#[derive(Deserialize)]
struct ReactionBody {
    id: u64,
    user: Option<Author>,
}

impl CommentBody {
    fn into_comment(self) -> Comment {
        Comment {
            id: crate::types::comment_id(self.id),
            author: self.user.map_or_default(|u| Person {
                username: u.login,
                display_name: None,
                avatar_url: u.avatar_url,
            }),
            body: self.body.unwrap_or_default(),
            created_at: self.created_at,
            reactions: self.reactions.map_or_default(|counts| {
                REACTIONS
                    .iter()
                    .filter_map(|content| {
                        let count = counts.get(*content)?.as_u64()?;
                        Some(Reaction {
                            content: (*content).to_owned(),
                            count: u32::try_from(count).ok().filter(|n| *n > 0)?,
                        })
                    })
                    .collect()
            }),
        }
    }
}

fn state_param(state: StateFilter) -> &'static str {
    match state {
        StateFilter::Open => "open",
        StateFilter::Closed => "closed",
        StateFilter::All => "all",
    }
}

/// A read of notifications that wants the list itself: GitHub answers
/// "not modified" for a list where one was only read on its website, so
/// a client that asks conditionally by itself (`ConditionalClient`) must
/// not for this one. It leaves a request with `Cache-Control` as it is.
fn whole_list(request: Request) -> Request {
    request.header("Cache-Control", "no-cache")
}

impl<C: HttpClient> Provider for GitHub<C> {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GitHub
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            create: true,
            create_in_organization: true,
            labels: true,
        }
    }

    fn current_user<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Account>> {
        Box::pin(async move {
            let response = self
                .send(Request::get(format!("{}/user", self.api)), Some(token))
                .await?;
            let user: User = self.parse(&response.body)?;
            Ok(Account {
                kind: ProviderKind::GitHub,
                host: self.host.clone(),
                api_url: self.api.clone(),
                username: user.login,
                display_name: user.name.filter(|n| !n.is_empty()),
                avatar_url: user.avatar_url,
            })
        })
    }

    /// GitHub lists a classic or OAuth token's scopes in `X-OAuth-Scopes`
    /// and its expiry in `GitHub-Authentication-Token-Expiration` on every
    /// response. Fine-grained and GitHub App tokens have permissions
    /// instead, which no response lists.
    fn token_info<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<TokenInfo>> {
        Box::pin(async move {
            let response = self
                .send(Request::get(format!("{}/user", self.api)), Some(token))
                .await?;
            let kind = token_kind(token);
            // A fine-grained or GitHub App token has permissions, not
            // scopes: an empty scopes header from one isn't "no scopes".
            let scopes = response
                .header("x-oauth-scopes")
                .filter(|_| !matches!(kind, TokenKind::FineGrained | TokenKind::GitHubApp))
                .map(token::scope_list);
            let expiry = match response
                .header("github-authentication-token-expiration")
                .and_then(token::parse_timestamp)
            {
                Some(at) => Expiry::At(at),
                // Only a classic token is known to have no expiry date
                // when GitHub sends none.
                None if kind == TokenKind::Classic => Expiry::Never,
                None => Expiry::Unknown,
            };
            let note = match (&scopes, kind) {
                (Some(_), _) => None,
                (None, TokenKind::FineGrained) => Some(
                    "GitHub doesn't report a fine-grained token's permissions, so Bonsai can't check them."
                        .to_owned(),
                ),
                (None, TokenKind::GitHubApp) => Some(
                    "GitHub doesn't report a GitHub App token's permissions, so Bonsai can't check them."
                        .to_owned(),
                ),
                (None, _) => Some("GitHub didn't report this token's scopes.".to_owned()),
            };
            Ok(TokenInfo {
                kind,
                shortfalls: scopes.as_deref().map_or_default(|scopes| {
                    let mut shortfalls = token::github_shortfalls(scopes);
                    if kind == TokenKind::OAuth {
                        // A sign-in's scopes can't be added to: only what
                        // signing in with Bonsai again would grant counts.
                        shortfalls.retain(|shortfall| {
                            SCOPES.split(' ').any(|scope| scope == shortfall.scope)
                        });
                    }
                    shortfalls
                }),
                scopes,
                expiry,
                note,
            })
        })
    }

    fn repositories<'a>(
        &'a self,
        token: &'a str,
        query: &'a RepositoryQuery,
    ) -> BoxFuture<'a, Result<Page<RemoteRepository>>> {
        Box::pin(self.list(token, &RepositoryScope::Mine, query))
    }

    fn can_discover(&self) -> bool {
        true
    }

    fn organizations<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let response = self
                .send(
                    Request::get(format!("{}/user/orgs?per_page=100", self.api)),
                    Some(token),
                )
                .await?;
            let orgs: Vec<Login> = self.parse(&response.body)?;
            Ok(orgs.into_iter().map(|o| o.login).collect())
        })
    }

    fn discover_repositories<'a>(
        &'a self,
        token: &'a str,
        scope: &'a RepositoryScope,
        query: &'a RepositoryQuery,
    ) -> BoxFuture<'a, Result<Page<RemoteRepository>>> {
        Box::pin(self.list(token, scope, query))
    }

    fn repository<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
            let response = self
                .send(
                    Request::get(format!(
                        "{}/repos/{}/{}",
                        self.api,
                        percent_encode(owner),
                        percent_encode(name)
                    )),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Repo>(&response.body)?.into_remote())
        })
    }

    fn create_repository<'a>(
        &'a self,
        token: &'a str,
        new: &'a NewRepository,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let url = match &new.owner {
                Some(org) => format!("{}/orgs/{}/repos", self.api, percent_encode(org)),
                None => format!("{}/user/repos", self.api),
            };
            let body = json!({
                "name": new.name,
                "description": new.description,
                "private": new.private,
                "auto_init": false,
            });
            let response = self
                .send(
                    Request::post(url, body.to_string()).header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Repo>(&response.body)?.into_remote())
        })
    }

    fn git_username(&self, _: &Account) -> String {
        "x-access-token".to_owned()
    }

    fn pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<PullRequest>>> {
        Box::pin(self.list_pulls(token, full_name, query))
    }

    fn issues<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<Issue>>> {
        Box::pin(self.list_issues(token, full_name, query))
    }

    fn searches_items(&self, _: ItemKind) -> bool {
        true
    }

    fn pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(self.pull(token, full_name, number))
    }

    fn create_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewPullRequest,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(self.open_pull(token, full_name, new))
    }

    fn comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<Comment>>> {
        Box::pin(async move {
            if kind != ItemKind::PullRequest {
                return self.list_comments(token, full_name, number).await;
            }
            // What a reviewer wrote as they approved, asked for changes or
            // commented is kept with the review, not among the comments.
            let (comments, messages) = futures::join!(
                self.list_comments(token, full_name, number),
                self.review_messages(token, full_name, number),
            );
            let mut comments = comments?;
            comments.extend(messages?);
            // Both are oldest first, in UTC.
            comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            Ok(comments)
        })
    }

    fn merge_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        options: &'a MergeOptions,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(self.merge(token, full_name, number, options))
    }

    fn create_issue<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewIssue,
    ) -> BoxFuture<'a, Result<Issue>> {
        Box::pin(self.open_issue(token, full_name, new))
    }

    fn supports_releases(&self) -> bool {
        true
    }

    fn release_flags(&self) -> bool {
        true
    }

    fn create_release<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewRelease,
    ) -> BoxFuture<'a, Result<Release>> {
        Box::pin(async move {
            let body = json!({
                "tag_name": new.tag,
                "name": new.name,
                "body": new.body,
                "draft": new.draft,
                "prerelease": new.prerelease,
            });
            let response = self
                .send(
                    Request::post(
                        format!("{}/releases", self.repo_url(full_name)?),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let release: ReleaseBody = self.parse(&response.body)?;
            Ok(release.into())
        })
    }

    fn releases<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Release>>> {
        Box::pin(async move {
            let url = format!("{}/releases?per_page=30", self.repo_url(full_name)?);
            let response = self.send(Request::get(url), Some(token)).await?;
            let releases: Vec<ReleaseBody> = self.parse(&response.body)?;
            Ok(releases.into_iter().map(Release::from).collect())
        })
    }

    fn delete_release<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        release: &'a Release,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let id = release
                .id
                .ok_or_else(|| Error::Rejected("This release has no id to delete it by.".into()))?;
            let url = format!("{}/releases/{id}", self.repo_url(full_name)?);
            self.send(Request::delete(url), Some(token)).await?;
            Ok(())
        })
    }

    fn update_release<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        release: &'a Release,
        edit: &'a ReleaseEdit,
    ) -> BoxFuture<'a, Result<Release>> {
        Box::pin(async move {
            let id = release
                .id
                .ok_or_else(|| Error::Rejected("This release has no id to edit it by.".into()))?;
            let body = json!({
                "name": edit.name,
                "body": edit.body,
                "draft": edit.draft,
                "prerelease": edit.prerelease,
            });
            let response = self
                .send(
                    Request::patch(
                        format!("{}/releases/{id}", self.repo_url(full_name)?),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let release: ReleaseBody = self.parse(&response.body)?;
            Ok(release.into())
        })
    }

    fn can_generate_release_notes(&self) -> bool {
        true
    }

    fn generate_release_notes<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        tag: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let response = self
                .send(
                    Request::post(
                        format!("{}/releases/generate-notes", self.repo_url(full_name)?),
                        json!({ "tag_name": tag }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<GeneratedNotes>(&response.body)?.body)
        })
    }

    // GitHub has no API to attach a file to a comment, so nothing uploads;
    // images people attached on the web are shown. They're kept on
    // `/user-attachments/` (older ones on `user-images.githubusercontent.com`)
    // and read without the token: a private repository's need the
    // browser's sign-in, and show as a link.
    fn fetch_image<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        url: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let attachment = path_on_host(url, &self.host)
                .is_some_and(|path| path.starts_with("/user-attachments/"));
            if !attachment && !url_on_host(url, "user-images.githubusercontent.com") {
                return Err(Error::NotFound);
            }
            let response = self.send(image_request(url), None).await?;
            image_bytes(response.body)
        })
    }

    fn can_upload_release_assets(&self) -> bool {
        true
    }

    fn upload_release_asset<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        release: &'a Release,
        file: AssetUpload,
    ) -> BoxFuture<'a, Result<ReleaseAsset>> {
        Box::pin(async move {
            let url = format!(
                "{}?name={}",
                self.upload_url(full_name, release)?,
                percent_encode(&file.name)
            );
            let response = self
                .send(
                    Request::post(url, Vec::new())
                        .file(FileBody::Raw(file.path))
                        .header("Content-Type", file.content_type),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<ReleaseAssetBody>(&response.body)?.into())
        })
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
            let event = match verdict {
                Verdict::Approve => "APPROVE",
                Verdict::RequestChanges => "REQUEST_CHANGES",
            };
            self.send(
                Request::post(
                    format!("{}/pulls/{number}/reviews", self.repo_url(full_name)?),
                    json!({ "event": event, "body": body }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn submit_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        head_sha: &'a str,
        verdict: Option<Verdict>,
        body: &'a str,
        comments: &'a [DraftComment],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let event = match verdict {
                Some(Verdict::Approve) => "APPROVE",
                Some(Verdict::RequestChanges) => "REQUEST_CHANGES",
                None => "COMMENT",
            };
            let comments = comments
                .iter()
                .map(|comment| {
                    let mut fields = line_fields(&comment.target)?;
                    fields["path"] = json!(comment.target.path);
                    fields["body"] = json!(comment.body);
                    Ok(fields)
                })
                .collect::<Result<Vec<_>>>()?;
            self.send(
                Request::post(
                    format!("{}/pulls/{number}/reviews", self.repo_url(full_name)?),
                    json!({
                        "commit_id": head_sha,
                        "event": event,
                        "body": body,
                        "comments": comments,
                    })
                    .to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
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
            let url = format!(
                "{}/pulls/{number}/comments?per_page=100",
                self.repo_url(full_name)?
            );
            let comments: Vec<ReviewComment> = self.newest_pages(token, url).await?;
            // Only GraphQL says which threads are resolved; a host
            // without it shows them as open. One that couldn't be
            // reached fails the read: resolved threads mustn't come
            // back as open ones.
            let resolved: std::collections::HashSet<u64> = if comments.is_empty() {
                std::collections::HashSet::new()
            } else {
                // Only GitHub refusing to say shows them as open:
                // anything else, a later page's too, fails the read.
                self.review_threads(token, full_name, number)
                    .await?
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|t| t.resolved)
                    .filter_map(|t| t.first_comment)
                    .collect()
            };
            Ok(comments
                .into_iter()
                .map(|c| {
                    let thread = c.in_reply_to_id.unwrap_or(c.id);
                    c.into_line_comment(resolved.contains(&thread))
                })
                .collect())
        })
    }

    fn add_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        head_sha: &'a str,
        target: &'a LineTarget,
        body: &'a str,
    ) -> BoxFuture<'a, Result<LineComment>> {
        Box::pin(async move {
            let mut fields = line_fields(target)?;
            fields["body"] = json!(body);
            fields["commit_id"] = json!(head_sha);
            fields["path"] = json!(target.path);
            let response = self
                .send(
                    Request::post(
                        format!("{}/pulls/{number}/comments", self.repo_url(full_name)?),
                        fields.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let c: ReviewComment = self.parse(&response.body)?;
            Ok(c.into_line_comment(false))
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
            let response = self
                .send(
                    Request::post(
                        format!(
                            "{}/pulls/{number}/comments/{id}/replies",
                            self.repo_url(full_name)?
                        ),
                        json!({ "body": body }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let c: ReviewComment = self.parse(&response.body)?;
            Ok(CommentBody {
                id: c.id,
                user: c.user,
                body: c.body,
                created_at: c.created_at,
                reactions: None,
            }
            .into_comment())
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
            // Threads are GraphQL-only: find the one whose first comment
            // is `thread`, then resolve it by its node id.
            let threads = self.review_threads(token, full_name, number).await??;
            let node = threads
                .into_iter()
                .find(|t| t.first_comment == Some(thread.parse().unwrap_or(0)))
                .ok_or(Error::NotFound)?
                .id;
            let mutation = if resolved {
                "mutation($id: ID!) { resolveReviewThread(input: {threadId: $id}) { thread { id } } }"
            } else {
                "mutation($id: ID!) { unresolveReviewThread(input: {threadId: $id}) { thread { id } } }"
            };
            self.graphql::<serde_json::Value>(token, mutation, json!({ "id": node }))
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
            let first = format!(
                "{}/pulls/{number}/files?per_page=100",
                self.repo_url(full_name)?
            );
            let mut url = Some(first.clone());
            let mut files: Vec<PullFile> = Vec::new();
            let mut read = crate::http::PagesRead::default();
            let mut pages = 0;
            let mut unread = None;
            // The host said there was a next page, which wasn't read.
            let mut cut = false;
            // GitHub lists at most 3,000 files, 100 a page, and doesn't
            // say when a pull request changes more: one with as many as
            // it lists is taken to.
            while pages < MOST_FILES / 100 {
                let Some(this) = url.take() else { break };
                // A page already read isn't again.
                if !read.asks(&this) {
                    cut = true;
                    break;
                }
                let response = match self.send(Request::get(this), Some(token)).await {
                    Ok(response) => response,
                    // The pages before one that wasn't answered stay.
                    Err(error) => {
                        unread = Some(crate::http::later_page_unread(error, pages > 0)?);
                        break;
                    }
                };
                // Nor is one that answers what an earlier page did.
                if !read.answers(&response.body) {
                    cut = true;
                    break;
                }
                let page: Vec<PullFile> = self.parse(&response.body)?;
                pages += 1;
                // The next page is the `Link` header's when that is on
                // this account's API, so the token never goes to another
                // host. A server whose links name another address than
                // the one signed in to (a GitHub Enterprise Server behind
                // another name) is asked for the page after this one
                // here: before, its list ended at the first page as if
                // that were all.
                url = response
                    .header("link")
                    .and_then(next_link)
                    .filter(|_| !page.is_empty())
                    .map(|next| {
                        if next.starts_with(&format!("{}/", self.api)) {
                            next
                        } else {
                            crate::http::numbered_page(&first, pages + 1)
                        }
                    });
                files.extend(page);
            }
            let more = cut || unread.is_some() || url.is_some() || files.len() >= MOST_FILES;
            let files = files
                .into_iter()
                .map(|file| ChangedFile {
                    change: match file.status.as_str() {
                        "added" => FileChange::Added,
                        "removed" => FileChange::Removed,
                        "renamed" => FileChange::Renamed,
                        _ => FileChange::Modified,
                    },
                    path: file.filename,
                    old_path: file.previous_filename,
                    additions: file.additions,
                    deletions: file.deletions,
                    patch: file.patch,
                })
                .collect();
            Ok(ChangedFiles {
                files,
                more,
                unread,
                lines_unread: None,
            })
        })
    }

    fn events<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<TimelineEvent>>> {
        Box::pin(async move {
            let url = format!(
                "{}/issues/{number}/events?per_page=100",
                self.repo_url(full_name)?
            );
            let events: Vec<IssueEvent> = self.newest_pages(token, url).await?;
            Ok(events
                .into_iter()
                .filter_map(IssueEvent::into_event)
                .collect())
        })
    }

    fn pull_commit_list<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullCommits>> {
        Box::pin(async move {
            let url = format!(
                "{}/pulls/{number}/commits?per_page=100",
                self.repo_url(full_name)?
            );
            let (commits, more): (Vec<HostCommit>, bool) =
                self.newest_pages_and_more(token, url).await?;
            Ok(PullCommits {
                commits: commits.into_iter().map(HostCommit::into_commit).collect(),
                more,
            })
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
            let url = format!(
                "{}/commits/{}/pulls?per_page=100",
                self.repo_url(full_name)?,
                percent_encode(sha)
            );
            let response = self
                .client
                .send(Self::authorize(Request::get(url), Some(token)))
                .await
                .map_err(|message| Error::Network {
                    host: self.host.clone(),
                    message,
                })?;
            // 422: a commit GitHub hasn't seen, such as one not pushed yet.
            if matches!(response.status, 404 | 422) {
                return Ok(Vec::new());
            }
            if !response.is_success() {
                return Err(self.error(&response));
            }
            let pulls: Vec<Pull> = self.parse(&response.body)?;
            Ok(pulls
                .into_iter()
                // Pull requests in forks that hold the commit too.
                .filter(|pull| {
                    pull.base
                        .repo
                        .as_ref()
                        .is_none_or(|repo| repo.full_name.eq_ignore_ascii_case(full_name))
                })
                .map(|pull| pull.into_pull_request(full_name))
                .collect())
        })
    }

    fn checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        Box::pin(async move {
            let repo = self.repo_url(full_name)?;
            let sha = percent_encode(sha);
            // Commit statuses, the older API that many CI services still
            // use, are checks too: the combined status keeps each
            // context's newest. One a check run already names isn't
            // listed twice. They're extra, so a host that won't list
            // them (404, 403) leaves the check runs; one that couldn't
            // be reached fails the read, rather than a failed status
            // going unshown. Both are asked at once.
            let (runs, statuses) = futures::join!(
                self.send(
                    Request::get(format!("{repo}/commits/{sha}/check-runs?per_page=100")),
                    Some(token),
                ),
                self.send(
                    Request::get(format!("{repo}/commits/{sha}/status?per_page=100")),
                    Some(token),
                ),
            );
            let first: CheckRuns = self.parse(&runs?.body)?;
            let runs = self.all_check_runs(token, &repo, &sha, first).await?;
            let home = self.repo_home(full_name);
            let mut checks: Vec<Check> = runs
                .into_iter()
                .map(|run| {
                    let (actions_run, job) = actions_run_and_job(&run, &home).unzip();
                    Check {
                        run: actions_run,
                        job: job.flatten(),
                        state: run_state(&run.status, run.conclusion.as_deref()),
                        name: run.name,
                        url: run.html_url,
                    }
                })
                .collect();
            let statuses = match statuses {
                Ok(response) => Some(response),
                Err(error) if error.is_no_answer() => return Err(error),
                Err(_) => None,
            };
            if let Some(response) = statuses
                && let Ok(combined) = self.parse::<CombinedStatus>(&response.body)
            {
                for status in combined.statuses {
                    if checks.iter().any(|c| c.name == status.context) {
                        continue;
                    }
                    checks.push(Check {
                        run: None,
                        job: None,
                        state: status_state(&status.state),
                        name: status.context,
                        url: status.target_url.filter(|u| !u.is_empty()),
                    });
                }
            }
            Ok(checks)
        })
    }

    fn can_comment_on_line_ranges(&self) -> bool {
        true
    }

    fn can_rerun_checks(&self) -> bool {
        true
    }

    fn rerun_failed_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async move {
            let repo = self.repo_url(full_name)?;
            let url = format!(
                "{repo}/commits/{}/check-runs?per_page=100",
                percent_encode(sha)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let first: CheckRuns = self.parse(&response.body)?;
            // Every page: a failed job of a large matrix may be past the
            // first hundred.
            let runs = self
                .all_check_runs(token, &repo, &percent_encode(sha), first)
                .await?;
            let home = self.repo_home(full_name);
            let mut ids: Vec<u64> = runs
                .iter()
                .filter(|run| failed(run))
                .filter_map(|run| actions_run_id(run, &home))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                return Err(Error::Rejected(
                    "None of the failed checks are GitHub Actions runs.".into(),
                ));
            }
            // Each is tried, whatever came of the one before.
            let mut results = Vec::with_capacity(ids.len());
            for id in &ids {
                results.push(
                    self.send(
                        Request::post(format!("{repo}/actions/runs/{id}/rerun-failed-jobs"), ""),
                        Some(token),
                    )
                    .await
                    .map(|_| ()),
                );
            }
            crate::types::started_of(results)
        })
    }

    fn can_list_runs(&self) -> bool {
        true
    }

    fn can_list_involved(&self) -> bool {
        true
    }

    fn can_add_ssh_key(&self) -> bool {
        true
    }

    fn add_ssh_key<'a>(
        &'a self,
        token: &'a str,
        title: &'a str,
        key: &'a str,
        usage: KeyUse,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // GitHub keeps signing keys apart from authentication keys, each
            // behind its own token scope.
            let mut lists = vec![("keys", "write:public_key")];
            if usage == KeyUse::SignInAndSigning {
                lists.push(("ssh_signing_keys", "write:ssh_signing_key"));
            }
            for (list, scope) in lists {
                let added = self
                    .send(
                        Request::post(
                            format!("{}/user/{list}", self.api),
                            json!({ "title": title, "key": key }).to_string(),
                        )
                        .header("Content-Type", "application/json"),
                        Some(token),
                    )
                    .await;
                match added {
                    Ok(_) => {}
                    // A token without the scope gets 404.
                    Err(Error::NotFound) => {
                        return Err(Error::Rejected(format!(
                            "This sign-in can't add SSH keys: its token needs the {scope} scope."
                        )));
                    }
                    // Already there, from an earlier try or by hand.
                    Err(Error::Rejected(message)) if message.contains("already in use") => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })
    }

    fn involved_pull_requests<'a>(
        &'a self,
        token: &'a str,
        involvement: Involvement,
    ) -> BoxFuture<'a, Result<Vec<InvolvedPull>>> {
        Box::pin(async move {
            let who = match involvement {
                Involvement::ReviewRequested => "review-requested:@me",
                Involvement::Authored => "author:@me",
            };
            let q = format!("is:pr is:open archived:false {who}");
            let url = format!(
                "{}/search/issues?q={}&sort=updated&order=desc&per_page=50",
                self.api,
                percent_encode(&q)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let found: IssueSearch = self.parse(&response.body)?;
            Ok(found
                .items
                .into_iter()
                .map(SearchedPull::into_involved)
                .collect())
        })
    }

    fn ci_runs<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<CiRun>>> {
        Box::pin(async move {
            let mut url = format!("{}/actions/runs?per_page=30", self.repo_url(full_name)?);
            if let Some(branch) = branch {
                url = format!("{url}&branch={}", percent_encode(branch));
            }
            let response = self.send(Request::get(url), Some(token)).await?;
            let runs: WorkflowRuns = self.parse(&response.body)?;
            Ok(runs
                .workflow_runs
                .into_iter()
                .map(|run| CiRun {
                    awaiting_approval: run.status == "waiting",
                    id: run.id,
                    state: run_state(&run.status, run.conclusion.as_deref()),
                    title: run
                        .display_title
                        .unwrap_or_else(|| run.name.clone().unwrap_or_default()),
                    name: run.name.unwrap_or_else(|| "Workflow".into()),
                    branch: run.head_branch.unwrap_or_default(),
                    sha: run.head_sha,
                    event: run.event,
                    created_at: run.created_at,
                    url: run.html_url,
                    actor: run.actor.map(|actor| actor.login),
                })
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
            let url = format!(
                "{}/actions/runs/{id}/jobs?per_page=100",
                self.repo_url(full_name)?
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let jobs: WorkflowJobs = self.parse(&response.body)?;
            Ok(jobs
                .jobs
                .into_iter()
                .map(|job| Check {
                    run: None,
                    state: run_state(&job.status, job.conclusion.as_deref()),
                    name: job.name,
                    url: job.html_url,
                    job: job.id.map(|id| id.to_string()),
                })
                .collect())
        })
    }

    /// GitHub answers with a redirect to the log file, which the client
    /// follows without the token.
    fn ci_job_log<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _run: u64,
        job: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let url = format!("{}/actions/jobs/{job}/logs", self.repo_url(full_name)?);
            let response = self.send(Request::get(url), Some(token)).await?;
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
            let action = if failed_only {
                "rerun-failed-jobs"
            } else {
                "rerun"
            };
            let url = format!("{}/actions/runs/{id}/{action}", self.repo_url(full_name)?);
            self.send(Request::post(url, ""), Some(token)).await?;
            Ok(())
        })
    }

    fn can_start_runs(&self) -> bool {
        true
    }

    fn workflows<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Workflow>>> {
        Box::pin(async move {
            let url = format!(
                "{}/actions/workflows?per_page=100",
                self.repo_url(full_name)?
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let list: WorkflowList = self.parse(&response.body)?;
            Ok(list
                .workflows
                .into_iter()
                .filter(|w| w.state == "active")
                .map(|w| Workflow {
                    id: w.id.to_string(),
                    name: w.name,
                    path: w.path,
                })
                .collect())
        })
    }

    fn start_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        workflow: &'a str,
        branch: &'a str,
        inputs: &'a RunInputs,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // GitHub takes at most 25 inputs, each as a string.
            if inputs.inputs.len() > MAX_DISPATCH_INPUTS {
                return Err(Error::Rejected(format!(
                    "GitHub starts a workflow with at most {MAX_DISPATCH_INPUTS} inputs."
                )));
            }
            let url = format!(
                "{}/actions/workflows/{}/dispatches",
                self.repo_url(full_name)?,
                percent_encode(workflow)
            );
            let mut body = json!({ "ref": branch });
            if !inputs.inputs.is_empty() {
                body["inputs"] = serde_json::Value::Object(inputs.inputs_as_strings());
            }
            self.send(
                Request::post(url, body.to_string()).header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn cancel_ci_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/actions/runs/{id}/cancel", self.repo_url(full_name)?);
            self.send(Request::post(url, ""), Some(token)).await?;
            Ok(())
        })
    }

    fn can_approve_deployments(&self) -> bool {
        true
    }

    /// The environments a run waits on (`GET .../pending_deployments`),
    /// with whether this account is one of their required reviewers.
    fn pending_approvals<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<PendingApproval>>> {
        Box::pin(async move {
            let url = format!(
                "{}/actions/runs/{run}/pending_deployments",
                self.repo_url(full_name)?
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let pending: Vec<PendingDeployment> = self.parse(&response.body)?;
            Ok(pending
                .into_iter()
                .map(|deployment| PendingApproval {
                    id: deployment.environment.id.to_string(),
                    environment: deployment.environment.name,
                    can_approve: Some(deployment.current_user_can_approve),
                    reviewers: deployment
                        .reviewers
                        .into_iter()
                        .filter_map(|r| {
                            let who = r.reviewer?;
                            who.login.or(who.slug).or(who.name)
                        })
                        .collect(),
                })
                .collect())
        })
    }

    /// `POST .../pending_deployments` with the environments' ids, which
    /// GitHub requires a comment for, if empty.
    fn review_deployments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
        approvals: &'a [PendingApproval],
        approve: bool,
        comment: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // Never a different set than the one shown: an id that isn't
            // an environment's stops it.
            let ids = approvals
                .iter()
                .map(|a| a.id.parse::<u64>().map_err(|_| Error::NotFound))
                .collect::<Result<Vec<u64>>>()?;
            if ids.is_empty() {
                return Err(Error::NotFound);
            }
            let url = format!(
                "{}/actions/runs/{run}/pending_deployments",
                self.repo_url(full_name)?
            );
            let body = json!({
                "environment_ids": ids,
                "state": if approve { "approved" } else { "rejected" },
                "comment": comment.trim(),
            });
            self.send(
                Request::post(url, body.to_string()).header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_list_artifacts(&self) -> bool {
        true
    }

    fn ci_artifacts<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiArtifact>>> {
        Box::pin(async move {
            let url = format!(
                "{}/actions/runs/{run}/artifacts?per_page=100",
                self.repo_url(full_name)?
            );
            let mut list = Vec::new();
            for page in self.pages(token, url).await? {
                list.extend(self.parse::<ArtifactList>(&page.body)?.artifacts);
            }
            let mut artifacts: Vec<CiArtifact> = list
                .into_iter()
                .map(|artifact| CiArtifact {
                    id: artifact.id.to_string(),
                    file_name: format!(
                        "{}.zip",
                        crate::types::safe_file_name(&artifact.name, "artifact")
                    ),
                    name: artifact.name,
                    size: artifact.size_in_bytes,
                    expired: artifact.expired,
                    expires_at: artifact.expires_at,
                    download_url: None,
                })
                .collect();
            // The ones that can still be downloaded first.
            artifacts.sort_by(|a, b| (a.expired, &a.name).cmp(&(b.expired, &b.name)));
            Ok(artifacts)
        })
    }

    /// GitHub answers with a redirect to blob storage on another host,
    /// which the client follows without the token.
    fn download_ci_artifact<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        artifact: &'a CiArtifact,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!(
                "{}/actions/artifacts/{}/zip",
                self.repo_url(full_name)?,
                percent_encode(&artifact.id)
            );
            self.download(Request::get(url), token, dest).await
        })
    }

    fn can_read_annotations(&self) -> bool {
        true
    }

    /// Each job of a workflow run is a check run; its annotations hang off
    /// that, at the job's `check_run_url`.
    fn ci_annotations<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiAnnotation>>> {
        Box::pin(async move {
            let repo = self.repo_url(full_name)?;
            let url = format!("{repo}/actions/runs/{run}/jobs?per_page=100");
            let response = self.send(Request::get(url), Some(token)).await?;
            let jobs: WorkflowJobs = self.parse(&response.body)?;
            let mut annotations = Vec::new();
            let mut asked = 0;
            for job in jobs.jobs {
                let Some(id) = job.id else { continue };
                if run_state(&job.status, job.conclusion.as_deref()) != CheckState::Failure {
                    continue;
                }
                // One request a failed job, so a large failed matrix stops
                // here; the rest still have their logs.
                if asked == MAX_ANNOTATED_JOBS {
                    break;
                }
                asked += 1;
                let check_run = job
                    .check_run_url
                    .as_deref()
                    .and_then(|url| url.rsplit('/').next())
                    .and_then(|id| id.parse::<u64>().ok())
                    .unwrap_or(id);
                let url = format!("{repo}/check-runs/{check_run}/annotations?per_page=100");
                let mut list = Vec::new();
                for page in self.pages(token, url).await? {
                    list.extend(self.parse::<Vec<AnnotationBody>>(&page.body)?);
                }
                annotations.extend(list.into_iter().map(|a| CiAnnotation {
                    job: id.to_string(),
                    path: a.path,
                    start_line: a.start_line.unwrap_or(0),
                    end_line: a.end_line.or(a.start_line).unwrap_or(0),
                    level: match a.annotation_level.as_deref() {
                        Some("failure") => AnnotationLevel::Failure,
                        Some("warning") => AnnotationLevel::Warning,
                        _ => AnnotationLevel::Notice,
                    },
                    title: a.title.filter(|t| !t.is_empty()),
                    message: a.message.unwrap_or_default(),
                }));
            }
            Ok(annotations)
        })
    }

    fn can_request_reviewers(&self) -> bool {
        true
    }

    fn reviewer_candidates<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Person>>> {
        Box::pin(async move {
            // Anyone who can be assigned has read access, which is what a
            // review request needs.
            let response = self
                .send(
                    Request::get(format!(
                        "{}/assignees?per_page=100",
                        self.repo_url(full_name)?
                    )),
                    Some(token),
                )
                .await?;
            let people: Vec<Author> = self.parse(&response.body)?;
            Ok(people.into_iter().map(Author::into_person).collect())
        })
    }

    fn request_reviewers<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewers: &'a [Reviewer],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::post(
                    format!(
                        "{}/pulls/{number}/requested_reviewers",
                        self.repo_url(full_name)?
                    ),
                    reviewers_body(reviewers).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_request_team_reviews(&self) -> bool {
        true
    }

    /// The teams with access to the repository that the account can see.
    /// A repository a user owns has none.
    fn reviewer_teams<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Reviewer>>> {
        Box::pin(async move {
            let url = format!("{}/teams?per_page=100", self.repo_url(full_name)?);
            let teams: Vec<TeamBody> = match self.send(Request::get(url), Some(token)).await {
                Ok(response) => self.parse(&response.body)?,
                Err(Error::NotFound) => Vec::new(),
                Err(error) => return Err(error),
            };
            Ok(teams.into_iter().map(TeamBody::into_reviewer).collect())
        })
    }

    /// Who is asked now (users and teams), and each reviewer's latest
    /// review, oldest reviewer first.
    fn reviewer_states<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<ReviewerStatus>>>> {
        Box::pin(async move {
            let pull = format!("{}/pulls/{number}", self.repo_url(full_name)?);
            // Who is asked and who reviewed, asked at once.
            let (asked, pages) = futures::join!(
                self.pages(token, format!("{pull}/requested_reviewers?per_page=100")),
                self.pages(token, format!("{pull}/reviews?per_page=100")),
            );
            // Each page holds some of the people and some of the teams.
            let mut requested = RequestedReviewers::default();
            for page in asked? {
                let more: RequestedReviewers = self.parse(&page.body)?;
                requested.users.extend(more.users);
                requested.teams.extend(more.teams);
            }
            let mut reviews = Vec::new();
            for page in pages? {
                reviews.extend(self.parse::<Vec<ReviewBody>>(&page.body)?);
            }
            let mut standing =
                crate::types::fold_reviews(reviews.into_iter().filter_map(|review| {
                    let user = review.user?;
                    let state = match review.state.as_str() {
                        "APPROVED" => ReviewState::Approved,
                        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
                        "COMMENTED" => ReviewState::Commented,
                        "DISMISSED" => ReviewState::Dismissed,
                        // A review still being written, the account's own.
                        _ => return None,
                    };
                    Some(crate::types::ReviewEntry {
                        reviewer: Reviewer::Person(user.login),
                        display_name: None,
                        avatar_url: user.avatar_url,
                        state,
                        id: Some(review.id.to_string()),
                    })
                }));
            let asked = requested
                .users
                .into_iter()
                .map(|user| (Reviewer::Person(user.login), user.avatar_url))
                .chain(
                    requested
                        .teams
                        .into_iter()
                        .map(|team| (team.into_reviewer(), None)),
                );
            for (reviewer, avatar_url) in asked {
                match standing.iter_mut().find(|s| s.reviewer.same_as(&reviewer)) {
                    Some(found) => found.state = ReviewState::Requested,
                    None => standing.push(ReviewerStatus {
                        avatar_url,
                        ..ReviewerStatus::requested(reviewer)
                    }),
                }
            }
            Ok(Some(standing))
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
        reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // `reviewers` is required, even when only a team goes.
            self.send(
                Request::delete_with(
                    format!(
                        "{}/pulls/{number}/requested_reviewers",
                        self.repo_url(full_name)?
                    ),
                    reviewers_body(std::slice::from_ref(reviewer)).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_rerequest_reviews(&self) -> bool {
        true
    }

    /// Re-requests the review (`requested_reviewers/rerequest`); a server
    /// without that endpoint takes the plain request, which asks again.
    fn rerequest_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!(
                "{}/pulls/{number}/requested_reviewers",
                self.repo_url(full_name)?
            );
            let body = reviewers_body(std::slice::from_ref(reviewer)).to_string();
            let again = self
                .send(
                    Request::post(format!("{url}/rerequest"), body.clone())
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await;
            match again {
                Ok(_) => Ok(()),
                Err(Error::NotFound) => {
                    self.send(
                        Request::post(url, body).header("Content-Type", "application/json"),
                        Some(token),
                    )
                    .await?;
                    Ok(())
                }
                Err(error) => Err(error),
            }
        })
    }

    fn can_dismiss_reviews(&self) -> bool {
        true
    }

    fn dismiss_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        review_id: &'a str,
        message: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::put(
                    format!(
                        "{}/pulls/{number}/reviews/{}/dismissals",
                        self.repo_url(full_name)?,
                        percent_encode(review_id)
                    ),
                    json!({ "message": message, "event": "DISMISS" }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_assign(&self) -> bool {
        true
    }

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
        Box::pin(async move {
            // Only GraphQL turns auto-merge on or off.
            let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
            let found: serde_json::Value = self
                .graphql(
                    token,
                    "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { id } } }",
                    json!({ "owner": owner, "name": name, "number": number }),
                )
                .await?;
            let id = found["repository"]["pullRequest"]["id"]
                .as_str()
                .ok_or(Error::NotFound)?
                .to_owned();
            let (query, variables) = match options {
                // Deleting the branch is the repository's own setting
                // here: there is no per-pull-request one.
                Some(options) => (
                    "mutation($id: ID!, $method: PullRequestMergeMethod!, $headline: String, $body: String, $head: GitObjectID) { enablePullRequestAutoMerge(input: {pullRequestId: $id, mergeMethod: $method, commitHeadline: $headline, commitBody: $body, expectedHeadOid: $head}) { clientMutationId } }",
                    json!({
                        "id": id,
                        "method": match options.method {
                            MergeMethod::Merge => "MERGE",
                            MergeMethod::Squash => "SQUASH",
                            MergeMethod::Rebase => "REBASE",
                        },
                        "headline": options
                            .title
                            .as_deref()
                            .map(str::trim)
                            .filter(|t| options.writes_commit() && !t.is_empty()),
                        "body": options
                            .message
                            .as_deref()
                            .map(str::trim)
                            .filter(|_| options.writes_commit()),
                        "head": options.expected_head,
                    }),
                ),
                None => (
                    "mutation($id: ID!) { disablePullRequestAutoMerge(input: {pullRequestId: $id}) { clientMutationId } }",
                    json!({ "id": id }),
                ),
            };
            let _: serde_json::Value = self.graphql(token, query, variables).await?;
            Ok(())
        })
    }

    fn can_update_branch(&self) -> bool {
        true
    }

    fn update_branch<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::put(
                    format!("{}/pulls/{number}/update-branch", self.repo_url(full_name)?),
                    "{}",
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    /// The repository's "Automatically delete head branches"
    /// (`delete_branch_on_merge`), which GitHub shows only to accounts
    /// that can push.
    fn deletes_branch_on_merge<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _number: u64,
    ) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async move {
            let response = self
                .send(Request::get(self.repo_url(full_name)?), Some(token))
                .await?;
            let repo: serde_json::Value = self.parse(&response.body)?;
            Ok(repo
                .get("delete_branch_on_merge")
                .and_then(serde_json::Value::as_bool))
        })
    }

    fn branch_setting_is_repository_wide(&self) -> bool {
        true
    }

    /// The merge API can't override the repository's setting.
    fn keeps_branch_when_asked(&self) -> bool {
        false
    }

    fn merge_readiness<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<crate::MergeReadiness>>> {
        Box::pin(self.readiness(token, full_name, number))
    }

    fn has_merge_queues(&self) -> bool {
        true
    }

    fn enqueue_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        expected_head: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.enqueue(token, full_name, number, expected_head))
    }

    fn dequeue_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.dequeue(token, full_name, number))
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
            // Only GraphQL changes a pull request's draft state.
            let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
            let found: serde_json::Value = self
                .graphql(
                    token,
                    "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { id } } }",
                    json!({ "owner": owner, "name": name, "number": number }),
                )
                .await?;
            let id = found["repository"]["pullRequest"]["id"]
                .as_str()
                .ok_or(Error::NotFound)?
                .to_owned();
            let mutation = if draft {
                "convertPullRequestToDraft"
            } else {
                "markPullRequestReadyForReview"
            };
            let _: serde_json::Value = self
                .graphql(
                    token,
                    &format!(
                        "mutation($id: ID!) {{ {mutation}(input: {{pullRequestId: $id}}) {{ clientMutationId }} }}"
                    ),
                    json!({ "id": id }),
                )
                .await?;
            Ok(None)
        })
    }

    fn set_assignees<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        number: u64,
        usernames: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // The issues endpoint assigns pull requests too.
            self.send(
                Request::patch(
                    format!("{}/issues/{number}", self.repo_url(full_name)?),
                    json!({ "assignees": usernames }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_react(&self) -> bool {
        true
    }

    fn toggle_reaction<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        _: u64,
        id: &'a str,
        content: &'a str,
        me: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let url = format!(
                "{}/issues/comments/{id}/reactions",
                self.repo_url(full_name)?
            );
            let response = self
                .send(
                    Request::get(format!(
                        "{url}?content={}&per_page=100",
                        percent_encode(content)
                    )),
                    Some(token),
                )
                .await?;
            let reactions: Vec<ReactionBody> = self.parse(&response.body)?;
            let mine = reactions.into_iter().find(|r| {
                r.user
                    .as_ref()
                    .is_some_and(|u| u.login.eq_ignore_ascii_case(me))
            });
            if let Some(mine) = mine {
                self.send(Request::delete(format!("{url}/{}", mine.id)), Some(token))
                    .await?;
                return Ok(false);
            }
            self.send(
                Request::post(url, json!({ "content": content }).to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(true)
        })
    }

    fn can_edit_line_comments(&self) -> bool {
        true
    }

    fn edit_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: u64,
        id: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::patch(
                    format!("{}/pulls/comments/{id}", self.repo_url(full_name)?),
                    json!({ "body": body }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn delete_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: u64,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::delete(format!("{}/pulls/comments/{id}", self.repo_url(full_name)?)),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_edit_comments(&self) -> bool {
        true
    }

    fn edit_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        _: u64,
        id: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::patch(
                    format!("{}/issues/comments/{id}", self.repo_url(full_name)?),
                    json!({ "body": body }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn delete_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        _: u64,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::delete(format!(
                    "{}/issues/comments/{id}",
                    self.repo_url(full_name)?
                )),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_list_notifications(&self) -> bool {
        true
    }

    fn notifications<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Notification>>> {
        Box::pin(async move {
            let url = format!("{}/notifications?per_page=50", self.repo_url(full_name)?);
            let response = self
                .send(whole_list(Request::get(url)), Some(token))
                .await?;
            let threads: Vec<ThreadBody> = self.parse(&response.body)?;
            Ok(threads
                .into_iter()
                .map(|thread| self.thread_notification(thread, Some(full_name)))
                .collect())
        })
    }

    fn can_list_all_notifications(&self) -> bool {
        true
    }

    fn all_notifications<'a>(
        &'a self,
        token: &'a str,
        last_modified: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll>> {
        Box::pin(async move {
            // Sent by hand: 304 Not Modified, the answer to most polls, is
            // not an error here.
            let request = Request::get(format!("{}/notifications?per_page=50", self.api));
            let request = match last_modified {
                Some(since) => request.header("If-Modified-Since", since),
                None => whole_list(request),
            };
            let response = self
                .client
                .send(Self::authorize(request, Some(token)))
                .await
                .map_err(|message| Error::Network {
                    host: self.host.clone(),
                    message,
                })?;
            let poll_interval = response
                .header("x-poll-interval")
                .and_then(|seconds| seconds.trim().parse().ok());
            let modified = response.header("last-modified").map(str::to_owned);
            if response.status == 304 {
                return Ok(NotificationPoll {
                    notifications: None,
                    last_modified: modified.or_else(|| last_modified.map(str::to_owned)),
                    poll_interval,
                });
            }
            if !response.is_success() {
                return Err(self.error(&response));
            }
            let mut threads: Vec<ThreadBody> = self.parse(&response.body)?;
            // A few more pages, while they stay on this API.
            let mut next = response
                .header("link")
                .and_then(next_link)
                .filter(|next| next.starts_with(&format!("{}/", self.api)));
            let mut pages = 1;
            while let Some(url) = next.take() {
                if pages == MAX_NOTIFICATION_PAGES {
                    break;
                }
                let page = self
                    .send(whole_list(Request::get(url)), Some(token))
                    .await?;
                threads.extend(self.parse::<Vec<ThreadBody>>(&page.body)?);
                next = page
                    .header("link")
                    .and_then(next_link)
                    .filter(|next| next.starts_with(&format!("{}/", self.api)));
                pages += 1;
            }
            Ok(NotificationPoll {
                notifications: Some(
                    threads
                        .into_iter()
                        .map(|thread| self.thread_notification(thread, None))
                        .collect(),
                ),
                last_modified: modified,
                poll_interval,
            })
        })
    }

    fn mark_all_notifications_read<'a>(
        &'a self,
        token: &'a str,
        read_before: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let body = match read_before {
                Some(at) => json!({ "last_read_at": at, "read": true }),
                None => json!({ "read": true }),
            };
            self.send(
                Request::put(format!("{}/notifications", self.api), body.to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn mark_notification_read<'a>(
        &'a self,
        token: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/notifications/threads/{}", self.api, percent_encode(id));
            self.send(Request::patch(url, Vec::new()), Some(token))
                .await?;
            Ok(())
        })
    }

    fn can_close_not_planned(&self) -> bool {
        true
    }

    fn close_not_planned<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::patch(
                    format!("{}/issues/{number}", self.repo_url(full_name)?),
                    json!({ "state": "closed", "state_reason": "not_planned" }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_fork(&self) -> bool {
        true
    }

    fn fork<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let response = self
                .send(
                    Request::post(format!("{}/forks", self.repo_url(full_name)?), "{}")
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Repo>(&response.body)?.into_remote())
        })
    }

    fn can_set_milestone(&self) -> bool {
        true
    }

    fn milestones<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Milestone>>> {
        Box::pin(async move {
            let response = self
                .send(
                    Request::get(format!(
                        "{}/milestones?state=open&sort=due_on&direction=asc&per_page=100",
                        self.repo_url(full_name)?
                    )),
                    Some(token),
                )
                .await?;
            let milestones: Vec<MilestoneBody> = self.parse(&response.body)?;
            Ok(milestones
                .into_iter()
                .map(MilestoneBody::into_milestone)
                .collect())
        })
    }

    fn set_milestone<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        number: u64,
        id: Option<u64>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // The issues endpoint sets a pull request's milestone too.
            self.send(
                Request::patch(
                    format!("{}/issues/{number}", self.repo_url(full_name)?),
                    json!({ "milestone": id }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn add_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        number: u64,
        body: &'a str,
    ) -> BoxFuture<'a, Result<Comment>> {
        Box::pin(self.post_comment(token, full_name, number, body))
    }

    fn set_open<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        number: u64,
        open: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.update_state(token, full_name, number, open))
    }

    fn edit_item<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _: ItemKind,
        number: u64,
        edit: &'a ItemEdit,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut body = serde_json::Map::new();
            if let Some(title) = &edit.title {
                body.insert("title".to_owned(), json!(title));
            }
            if let Some(text) = &edit.body {
                body.insert("body".to_owned(), json!(text));
            }
            if let Some(labels) = &edit.labels {
                body.insert("labels".to_owned(), json!(labels));
            }
            // Only the pulls endpoint changes the base.
            if let Some(base) = &edit.base {
                self.send(
                    Request::patch(
                        format!("{}/pulls/{number}", self.repo_url(full_name)?),
                        json!({ "base": base }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            }
            if body.is_empty() {
                return Ok(());
            }
            // The issues endpoint edits pull requests too.
            self.send(
                Request::patch(
                    format!("{}/issues/{number}", self.repo_url(full_name)?),
                    serde_json::Value::Object(body).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn repo_labels<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Label>>> {
        Box::pin(async move {
            let response = self
                .send(
                    Request::get(format!("{}/labels?per_page=100", self.repo_url(full_name)?)),
                    Some(token),
                )
                .await?;
            let labels: Vec<LabelBody> = self.parse(&response.body)?;
            Ok(labels.into_iter().map(LabelBody::into_label).collect())
        })
    }

    fn can_create_labels(&self) -> bool {
        true
    }

    fn create_label<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        name: &'a str,
        color: &'a str,
    ) -> BoxFuture<'a, Result<Label>> {
        Box::pin(async move {
            let response = self
                .send(
                    Request::post(
                        format!("{}/labels", self.repo_url(full_name)?),
                        json!({ "name": name, "color": color }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let label: LabelBody = self.parse(&response.body)?;
            Ok(label.into_label())
        })
    }

    fn pull_request_ref(&self, number: u64) -> Option<String> {
        Some(format!("pull/{number}/head"))
    }

    fn can_sync_viewed(&self) -> bool {
        true
    }

    fn viewed_files<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<FileViews>> {
        Box::pin(async move {
            let (owner, name) = full_name.split_once('/').ok_or(Error::NotFound)?;
            let query = "query($owner: String!, $name: String!, $number: Int!, $after: String) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { id files(first: 100, after: $after) { nodes { path viewerViewedState } pageInfo { hasNextPage endCursor } } } } }";
            let mut views = FileViews::default();
            let mut after: Option<String> = None;
            // As many files as the REST list gives: 3,000.
            for _ in 0..30 {
                let data: ViewedData = self
                    .graphql(
                        token,
                        query,
                        json!({ "owner": owner, "name": name, "number": number, "after": after }),
                    )
                    .await?;
                let pull = data
                    .repository
                    .and_then(|r| r.pull_request)
                    .ok_or(Error::NotFound)?;
                views.pull_id = pull.id;
                let Some(files) = pull.files else {
                    break;
                };
                for file in files.nodes {
                    match file.viewer_viewed_state.as_str() {
                        "VIEWED" => views.viewed.push(file.path),
                        "DISMISSED" => views.changed.push(file.path),
                        _ => {}
                    }
                }
                match files.page_info {
                    Some(PageInfo {
                        has_next_page: true,
                        end_cursor: Some(cursor),
                    }) => after = Some(cursor),
                    _ => break,
                }
            }
            Ok(views)
        })
    }

    fn set_file_viewed<'a>(
        &'a self,
        token: &'a str,
        pull_id: &'a str,
        path: &'a str,
        viewed: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let query = if viewed {
                "mutation($id: ID!, $path: String!) { markFileAsViewed(input: {pullRequestId: $id, path: $path}) { clientMutationId } }"
            } else {
                "mutation($id: ID!, $path: String!) { unmarkFileAsViewed(input: {pullRequestId: $id, path: $path}) { clientMutationId } }"
            };
            let _: serde_json::Value = self
                .graphql(token, query, json!({ "id": pull_id, "path": path }))
                .await?;
            Ok(())
        })
    }

    fn last_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        username: &'a str,
    ) -> BoxFuture<'a, Result<Option<LastReview>>> {
        Box::pin(async move {
            let mut url = format!(
                "{}/pulls/{number}/reviews?per_page=100",
                self.repo_url(full_name)?
            );
            let mut last = None;
            // Oldest first; the newest review is on the last page.
            for _ in 0..10 {
                let response = self.send(Request::get(url), Some(token)).await?;
                let reviews: Vec<ReviewSummary> = self.parse(&response.body)?;
                for review in reviews {
                    let mine = review
                        .user
                        .as_ref()
                        .is_some_and(|u| u.login.eq_ignore_ascii_case(username));
                    // A pending review hasn't been sent yet.
                    if mine
                        && review.state != "PENDING"
                        && let Some(commit) = review.commit_id
                    {
                        last = Some(LastReview {
                            commit,
                            submitted_at: review.submitted_at,
                        });
                    }
                }
                match response.header("link").and_then(next_link) {
                    Some(next) => url = next,
                    None => break,
                }
            }
            Ok(last)
        })
    }
}

/// The URL marked `rel="next"` in a `Link` header.
pub(crate) fn next_link(link: &str) -> Option<String> {
    crate::http::link_rel(link, "next")
}

/// What the device flow shows the user.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds until the code expires.
    pub expires_in: u64,
    /// Seconds to wait between polls.
    pub interval: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub enum DevicePoll {
    /// The user has not finished yet; poll again after the interval.
    Pending,
    /// Polling too fast: wait this many seconds between polls from now on.
    SlowDown(u64),
    Token(String),
    Expired,
    Denied,
}

impl std::fmt::Debug for DevicePoll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => f.write_str("Pending"),
            Self::SlowDown(s) => write!(f, "SlowDown({s})"),
            Self::Token(_) => f.write_str("Token(***)"),
            Self::Expired => f.write_str("Expired"),
            Self::Denied => f.write_str("Denied"),
        }
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
    interval: Option<u64>,
}

/// The scopes a refused request would have needed, any one of them, when
/// GitHub says which (`X-Accepted-OAuth-Scopes`) and the token, whose
/// scopes GitHub also lists (`X-OAuth-Scopes`), has none of them. Only
/// classic and OAuth tokens carry these.
fn missing_scopes(response: &Response) -> Option<Vec<String>> {
    let granted = token::scope_list(response.header("x-oauth-scopes")?);
    let accepted = token::scope_list(response.header("x-accepted-oauth-scopes")?);
    // GitHub names only `repo` for a repository's endpoints, though
    // `public_repo` is enough on a public one: a refusal there is about
    // something else, such as a protected branch or the account's role.
    if accepted.iter().any(|scope| scope == "repo")
        && granted.iter().any(|scope| scope == "public_repo")
    {
        return None;
    }
    (!accepted.is_empty()
        && !accepted
            .iter()
            .any(|scope| token::github_covers(&granted, scope)))
    .then_some(accepted)
}

/// The URL in `X-GitHub-SSO: required; url=https://…` that authorizes the
/// token for the organization's single sign-on.
fn sso_url(header: &str) -> Option<String> {
    header
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("url="))
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

/// `X-Accepted-GitHub-Permissions: contents=write; pull_requests=read`
/// in words: each `;`-separated set is one way to be allowed, such as
/// "Contents (write)" or "Pull requests (read)".
fn permission_words(header: &str) -> Vec<String> {
    header
        .split(';')
        .map(|set| {
            set.split(',')
                .filter_map(|pair| {
                    let (name, level) = pair.trim().split_once('=')?;
                    let name = name.replace('_', " ");
                    let mut chars = name.chars();
                    let first = chars.next()?.to_uppercase().collect::<String>();
                    Some(format!("{first}{} ({level})", chars.as_str()))
                })
                .collect::<Vec<_>>()
                .join(" and ")
        })
        .filter(|words| !words.is_empty())
        .collect()
}

/// The token's kind from its prefix, as GitHub's token formats name them.
fn token_kind(token: &str) -> TokenKind {
    if token.starts_with("ghp_") {
        TokenKind::Classic
    } else if token.starts_with("github_pat_") {
        TokenKind::FineGrained
    } else if token.starts_with("gho_") {
        TokenKind::OAuth
    } else if token.starts_with("ghu_") || token.starts_with("ghs_") {
        TokenKind::GitHubApp
    } else {
        TokenKind::Unknown
    }
}

#[derive(Deserialize)]
struct ErrorBody {
    message: String,
    #[serde(default)]
    errors: Vec<ErrorDetail>,
}

#[derive(Deserialize)]
struct ErrorDetail {
    message: Option<String>,
}

impl ErrorBody {
    fn describe(self) -> String {
        match self.errors.into_iter().find_map(|e| e.message) {
            Some(detail) => format!("{}: {detail}", self.message),
            None => self.message,
        }
    }
}

#[derive(Deserialize)]
struct User {
    login: String,
    name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct Author {
    login: String,
    avatar_url: Option<String>,
}

impl Author {
    fn into_person(self) -> Person {
        Person {
            username: self.login,
            display_name: None,
            avatar_url: self.avatar_url,
        }
    }
}

/// A team, as review requests and a repository's teams name it.
#[derive(Deserialize)]
struct TeamBody {
    name: String,
    slug: String,
}

impl TeamBody {
    fn into_reviewer(self) -> Reviewer {
        Reviewer::Team {
            slug: self.slug,
            name: self.name,
        }
    }
}

/// Who a pull request's review is asked of now, or a page of them.
#[derive(Default, Deserialize)]
struct RequestedReviewers {
    #[serde(default)]
    users: Vec<Author>,
    #[serde(default)]
    teams: Vec<TeamBody>,
}

/// One of a pull request's reviews.
#[derive(Deserialize)]
struct ReviewBody {
    id: u64,
    user: Option<Author>,
    state: String,
}

/// The body that asks or stops asking `reviewers`: people by login,
/// teams by slug.
fn reviewers_body(reviewers: &[Reviewer]) -> serde_json::Value {
    let people: Vec<&str> = reviewers
        .iter()
        .filter(|r| !r.is_team())
        .map(Reviewer::key)
        .collect();
    let teams: Vec<&str> = reviewers
        .iter()
        .filter(|r| r.is_team())
        .map(Reviewer::key)
        .collect();
    let mut body = json!({ "reviewers": people });
    if !teams.is_empty() {
        body["team_reviewers"] = json!(teams);
    }
    body
}

#[derive(Deserialize)]
struct LabelBody {
    name: String,
    color: Option<String>,
}

impl LabelBody {
    fn into_label(self) -> Label {
        Label {
            name: self.name,
            color: self.color.filter(|c| c.len() == 6),
        }
    }
}

#[derive(Deserialize)]
struct GraphQlResponse<T> {
    data: Option<T>,
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Deserialize)]
struct GraphQlError {
    message: String,
    /// What kind of error, such as `RATE_LIMITED`, `NOT_FOUND` or
    /// `FORBIDDEN`, where GitHub says.
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl GraphQlError {
    /// Whether GitHub refused to say: not there for this token, or not
    /// for it to read.
    fn withheld(&self) -> bool {
        matches!(
            self.kind.as_deref(),
            Some("NOT_FOUND" | "FORBIDDEN" | "INSUFFICIENT_SCOPES")
        )
    }

    fn into_error(self) -> Error {
        match self.kind.as_deref() {
            // A limit GraphQL answers with 200: read again later, like
            // REST's.
            Some("RATE_LIMITED") => Error::RateLimited("GitHub".to_owned(), None),
            _ => Error::Rejected(self.message),
        }
    }
}

struct ThreadInfo {
    id: String,
    resolved: bool,
    first_comment: Option<u64>,
}

#[derive(Deserialize)]
struct ThreadsData {
    repository: Option<ThreadsRepository>,
}

#[derive(Deserialize)]
struct ThreadsRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<ThreadsPull>,
}

#[derive(Deserialize)]
struct ThreadsPull {
    #[serde(rename = "reviewThreads")]
    review_threads: Nodes<ThreadNode>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
    /// Where the list goes on, when it was asked for.
    #[serde(rename = "pageInfo")]
    page_info: Option<PageInfo>,
}

#[derive(Deserialize)]
struct ThreadNode {
    id: String,
    #[serde(rename = "isResolved")]
    is_resolved: bool,
    comments: Nodes<ThreadComment>,
}

#[derive(Deserialize)]
struct ThreadComment {
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
}

#[derive(Deserialize)]
struct ReviewComment {
    id: u64,
    in_reply_to_id: Option<u64>,
    path: String,
    /// `None` when the line is no longer in the diff.
    line: Option<u32>,
    /// The first line of a comment on several lines.
    #[serde(default)]
    start_line: Option<u32>,
    /// The side `start_line` is on.
    #[serde(default)]
    start_side: Option<String>,
    side: Option<String>,
    user: Option<CommentUser>,
    body: Option<String>,
    created_at: String,
}

impl ReviewComment {
    fn into_line_comment(self, resolved: bool) -> LineComment {
        let left = self.side.as_deref() == Some("LEFT");
        // A range's start takes its end's side when GitHub leaves it out.
        let start_left = match self.start_side.as_deref() {
            Some(side) => side == "LEFT",
            None => left,
        };
        let start = self.start_line.filter(|start| {
            // The same line twice is a comment on one line.
            !(start_left == left && Some(*start) == self.line)
        });
        LineComment {
            path: self.path,
            line: if left { None } else { self.line },
            old_line: if left { self.line } else { None },
            start_line: start.filter(|_| !start_left),
            old_start_line: start.filter(|_| start_left),
            thread: self.in_reply_to_id.unwrap_or(self.id).to_string(),
            resolved,
            comment: CommentBody {
                id: self.id,
                user: self.user,
                body: self.body,
                created_at: self.created_at,
                reactions: None,
            }
            .into_comment(),
        }
    }
}

/// Where a review comment goes: its last line and side, and for a
/// comment on several lines its first line and side too.
fn line_fields(target: &LineTarget) -> Result<serde_json::Value> {
    let side = |new: Option<u32>, old: Option<u32>| match (new, old) {
        (Some(line), _) => Some((line, "RIGHT")),
        (None, Some(line)) => Some((line, "LEFT")),
        (None, None) => None,
    };
    let Some((line, end_side)) = side(target.new_line, target.old_line) else {
        return Err(Error::Rejected("Pick a line to comment on.".into()));
    };
    let mut fields = json!({ "line": line, "side": end_side });
    if let Some((start, start_side)) = target
        .start
        .and_then(|start| match (end_side, start.old_line) {
            // An unchanged first line is on both sides: it takes the last
            // line's, so the range stays on one side where it can.
            ("LEFT", Some(old)) => Some((old, "LEFT")),
            _ => side(start.new_line, start.old_line),
        })
        .filter(|start| *start != (line, end_side))
    {
        fields["start_line"] = json!(start);
        fields["start_side"] = json!(start_side);
    }
    Ok(fields)
}

#[derive(Deserialize)]
struct HostCommit {
    sha: String,
    html_url: Option<String>,
    commit: HostCommitDetail,
    author: Option<HostCommitUser>,
}

#[derive(Deserialize)]
struct HostCommitDetail {
    message: String,
    author: Option<HostCommitAuthor>,
}

#[derive(Deserialize)]
struct HostCommitAuthor {
    #[serde(default)]
    name: String,
    #[serde(default)]
    date: String,
}

#[derive(Deserialize)]
struct HostCommitUser {
    login: String,
}

impl HostCommit {
    fn into_commit(self) -> PullCommit {
        let (name, date) = self.commit.author.map_or_default(|a| (a.name, a.date));
        PullCommit {
            title: crate::commit_title(&self.commit.message),
            author: self.author.map_or(name, |user| user.login),
            created_at: date,
            web_url: self.html_url,
            sha: self.sha,
        }
    }
}

#[derive(Deserialize)]
struct ViewedData {
    repository: Option<ViewedRepository>,
}

#[derive(Deserialize)]
struct ViewedRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<ViewedPull>,
}

#[derive(Deserialize)]
struct ViewedPull {
    id: String,
    files: Option<ViewedFiles>,
}

#[derive(Deserialize)]
struct ViewedFiles {
    nodes: Vec<ViewedFile>,
    #[serde(rename = "pageInfo")]
    page_info: Option<PageInfo>,
}

#[derive(Deserialize)]
struct ViewedFile {
    path: String,
    /// `VIEWED`, `UNVIEWED`, or `DISMISSED` when it changed since.
    #[serde(rename = "viewerViewedState")]
    viewer_viewed_state: String,
}

#[derive(Deserialize)]
struct PageInfo {
    #[serde(rename = "hasNextPage")]
    has_next_page: bool,
    #[serde(rename = "endCursor")]
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct ReviewSummary {
    user: Option<Login>,
    #[serde(default)]
    state: String,
    commit_id: Option<String>,
    submitted_at: Option<String>,
}

#[derive(Deserialize)]
struct PullFile {
    filename: String,
    previous_filename: Option<String>,
    status: String,
    #[serde(default)]
    additions: u32,
    #[serde(default)]
    deletions: u32,
    patch: Option<String>,
}

/// A commit's combined status: each context's newest status.
#[derive(Deserialize)]
struct CombinedStatus {
    #[serde(default)]
    statuses: Vec<CommitStatus>,
}

#[derive(Deserialize)]
struct CommitStatus {
    context: String,
    /// `error`, `failure`, `pending` or `success`.
    state: String,
    target_url: Option<String>,
}

fn status_state(state: &str) -> CheckState {
    match state {
        "success" => CheckState::Success,
        "failure" | "error" => CheckState::Failure,
        _ => CheckState::Pending,
    }
}

#[derive(Deserialize)]
struct CheckRuns {
    /// How many there are, on every page.
    #[serde(default)]
    total_count: usize,
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct CheckRun {
    name: String,
    status: String,
    conclusion: Option<String>,
    html_url: Option<String>,
    #[serde(default)]
    details_url: Option<String>,
}

/// The GitHub Actions workflow run a check run belongs to, from its link:
/// `{home}/actions/runs/{id}/job/{job}`, `home` being the repository's
/// page on the web. Checks from other apps have none.
fn actions_run_id(run: &CheckRun, home: &str) -> Option<u64> {
    actions_run_and_job(run, home).map(|(id, _)| id)
}

/// What follows `home`, the repository's page, in `url`: `None` for a
/// link to anywhere else, another repository's page included. The
/// host's and the repository's names are the same in any case.
fn under_home<'a>(url: &'a str, home: &str) -> Option<&'a str> {
    let start = url.get(..home.len())?;
    start.eq_ignore_ascii_case(home).then(|| &url[home.len()..])
}

/// [`actions_run_id`], and the run's job the check run is, which the
/// link names too: its log is read by that id.
fn actions_run_and_job(run: &CheckRun, home: &str) -> Option<(u64, Option<String>)> {
    [run.details_url.as_deref(), run.html_url.as_deref()]
        .into_iter()
        .flatten()
        .find_map(|url| {
            // Only this repository's own pages: another service's link,
            // or another repository's, may read alike, and its number
            // would name some other run here.
            let rest = under_home(url, home)?.strip_prefix("/actions/runs/")?;
            let mut parts = rest.split(['/', '?', '#']);
            let id = parts.next()?.parse().ok()?;
            let job = (parts.next() == Some("job"))
                .then(|| parts.next())
                .flatten()
                .filter(|job| !job.is_empty() && job.bytes().all(|b| b.is_ascii_digit()))
                .map(str::to_owned);
            Some((id, job))
        })
}

/// How far a check run, workflow run or job has got, from its status and
/// conclusion.
fn run_state(status: &str, conclusion: Option<&str>) -> CheckState {
    match (status, conclusion) {
        ("completed", Some("success")) => CheckState::Success,
        ("completed", Some("failure" | "timed_out" | "action_required" | "startup_failure")) => {
            CheckState::Failure
        }
        ("completed", _) => CheckState::Skipped,
        _ => CheckState::Pending,
    }
}

/// An environment a workflow run waits on.
#[derive(Deserialize)]
struct PendingDeployment {
    environment: PendingEnvironment,
    #[serde(default)]
    current_user_can_approve: bool,
    #[serde(default)]
    reviewers: Vec<DeploymentReviewer>,
}

#[derive(Deserialize)]
struct PendingEnvironment {
    id: u64,
    #[serde(default)]
    name: String,
}

/// A user (`login`) or team (`slug`, `name`) who may approve.
#[derive(Deserialize)]
struct DeploymentReviewer {
    reviewer: Option<ReviewerName>,
}

#[derive(Deserialize)]
struct ReviewerName {
    login: Option<String>,
    slug: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct WorkflowRuns {
    workflow_runs: Vec<WorkflowRun>,
}

#[derive(Deserialize)]
struct WorkflowRun {
    id: u64,
    name: Option<String>,
    #[serde(default)]
    display_title: Option<String>,
    head_branch: Option<String>,
    head_sha: String,
    event: String,
    status: String,
    conclusion: Option<String>,
    created_at: String,
    html_url: String,
    #[serde(default)]
    actor: Option<Login>,
}

#[derive(Deserialize)]
struct WorkflowJobs {
    jobs: Vec<WorkflowJob>,
}

#[derive(Deserialize)]
struct WorkflowJob {
    #[serde(default)]
    id: Option<u64>,
    name: String,
    status: String,
    conclusion: Option<String>,
    html_url: Option<String>,
    /// `…/check-runs/{id}`: the check run the job reports as.
    #[serde(default)]
    check_run_url: Option<String>,
}

#[derive(Deserialize)]
struct ArtifactList {
    artifacts: Vec<ArtifactBody>,
}

#[derive(Deserialize)]
struct ArtifactBody {
    id: u64,
    name: String,
    #[serde(default)]
    size_in_bytes: Option<u64>,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    expires_at: Option<String>,
}

#[derive(Deserialize)]
struct AnnotationBody {
    path: String,
    #[serde(default)]
    start_line: Option<u32>,
    #[serde(default)]
    end_line: Option<u32>,
    #[serde(default)]
    annotation_level: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Whether a finished check run counts as failed.
fn failed(run: &CheckRun) -> bool {
    run.status == "completed"
        && matches!(
            run.conclusion.as_deref(),
            Some("failure" | "timed_out" | "action_required" | "startup_failure" | "cancelled")
        )
}

#[derive(Deserialize)]
struct FullName {
    full_name: String,
}

#[derive(Deserialize)]
struct PullRef {
    #[serde(rename = "ref")]
    name: String,
    sha: Option<String>,
    repo: Option<FullName>,
    /// The head as `owner:branch`.
    label: Option<String>,
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    title: String,
    body: Option<String>,
    user: Option<Author>,
    state: String,
    #[serde(default)]
    draft: bool,
    merged_at: Option<String>,
    /// Set when the pull request will merge once its checks pass.
    #[serde(default)]
    auto_merge: Option<serde_json::Value>,
    head: PullRef,
    base: PullRef,
    #[serde(default)]
    labels: Vec<LabelBody>,
    #[serde(default)]
    requested_reviewers: Vec<Author>,
    #[serde(default)]
    requested_teams: Vec<TeamBody>,
    #[serde(default)]
    assignees: Vec<Author>,
    milestone: Option<MilestoneBody>,
    comments: Option<u32>,
    created_at: String,
    updated_at: String,
    html_url: String,
}

#[derive(Deserialize)]
struct MilestoneBody {
    number: u64,
    title: String,
    /// RFC 3339.
    due_on: Option<String>,
}

impl MilestoneBody {
    fn into_milestone(self) -> Milestone {
        Milestone {
            id: self.number,
            title: self.title,
            due_on: self.due_on.map(|due| due.chars().take(10).collect()),
        }
    }
}

impl Pull {
    fn into_pull_request(self, full_name: &str) -> PullRequest {
        let state = match (self.state.as_str(), self.merged_at.is_some(), self.draft) {
            (_, true, _) => ItemState::Merged,
            ("closed", ..) => ItemState::Closed,
            (_, _, true) => ItemState::Draft,
            _ => ItemState::Open,
        };
        PullRequest {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            author: self.user.map_or_default(Author::into_person),
            state,
            // No repository is a fork that is gone: still a fork, whose
            // branch isn't this repository's branch of the same name.
            head_fork: match self.head.repo {
                Some(repo) => Some(repo.full_name).filter(|r| !r.eq_ignore_ascii_case(full_name)),
                None => Some(crate::types::fork_from_label(self.head.label.as_deref())),
            },
            head: self.head.name,
            head_sha: self.head.sha,
            base: self.base.name,
            auto_merge: self.auto_merge.is_some(),
            labels: self.labels.into_iter().map(LabelBody::into_label).collect(),
            reviewers: self
                .requested_reviewers
                .into_iter()
                .map(|r| Reviewer::Person(r.login))
                .chain(
                    self.requested_teams
                        .into_iter()
                        .map(TeamBody::into_reviewer),
                )
                .collect(),
            assignees: self.assignees.into_iter().map(|a| a.login).collect(),
            milestone: self.milestone.map(MilestoneBody::into_milestone),
            comments: self.comments,
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.html_url,
        }
    }
}

#[derive(Deserialize)]
struct IssueBody {
    number: u64,
    title: String,
    body: Option<String>,
    user: Option<Author>,
    state: String,
    #[serde(default)]
    labels: Vec<LabelBody>,
    #[serde(default)]
    assignees: Vec<Author>,
    milestone: Option<MilestoneBody>,
    comments: Option<u32>,
    created_at: String,
    updated_at: String,
    html_url: String,
    pull_request: Option<serde_json::Value>,
    state_reason: Option<String>,
}

impl IssueBody {
    fn into_issue(self) -> Issue {
        Issue {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            author: self.user.map_or_default(Author::into_person),
            state: if self.state == "closed" {
                ItemState::Closed
            } else {
                ItemState::Open
            },
            labels: self.labels.into_iter().map(LabelBody::into_label).collect(),
            assignees: self.assignees.into_iter().map(|a| a.login).collect(),
            milestone: self.milestone.map(MilestoneBody::into_milestone),
            comments: self.comments,
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.html_url,
            not_planned: self.state_reason.as_deref() == Some("not_planned"),
            kinds: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct IssueSearch {
    items: Vec<SearchedPull>,
}

/// A pull request as the issue search reports it: an issue with its
/// repository's API URL and no branches.
#[derive(Deserialize)]
struct SearchedPull {
    #[serde(flatten)]
    issue: IssueBody,
    repository_url: String,
    #[serde(default)]
    draft: bool,
}

impl SearchedPull {
    fn into_involved(self) -> InvolvedPull {
        // `https://api.github.com/repos/owner/name`
        let repository = self
            .repository_url
            .split("/repos/")
            .nth(1)
            .unwrap_or(&self.repository_url)
            .to_owned();
        let draft = self.draft;
        let issue = self.issue.into_issue();
        InvolvedPull {
            repository,
            pull: PullRequest {
                number: issue.number,
                title: issue.title,
                body: issue.body,
                author: issue.author,
                state: if draft {
                    ItemState::Draft
                } else {
                    ItemState::Open
                },
                head: String::new(),
                head_fork: None,
                head_sha: None,
                base: String::new(),
                auto_merge: false,
                labels: issue.labels,
                reviewers: Vec::new(),
                assignees: issue.assignees,
                milestone: issue.milestone,
                comments: issue.comments,
                created_at: issue.created_at,
                updated_at: issue.updated_at,
                web_url: issue.web_url,
            },
        }
    }
}

#[derive(Deserialize)]
struct SearchResults {
    items: Vec<Repo>,
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
    name: String,
    owner: Login,
    description: Option<String>,
    private: bool,
    fork: bool,
    #[serde(default)]
    archived: bool,
    default_branch: Option<String>,
    clone_url: String,
    ssh_url: Option<String>,
    html_url: String,
    updated_at: Option<String>,
    stargazers_count: Option<u64>,
    language: Option<String>,
}

impl Repo {
    fn into_remote(self) -> RemoteRepository {
        RemoteRepository {
            full_name: self.full_name,
            owner: self.owner.login,
            name: self.name,
            description: self.description.filter(|d| !d.is_empty()),
            private: self.private,
            fork: self.fork,
            archived: self.archived,
            default_branch: self.default_branch,
            clone_https: self.clone_url,
            clone_ssh: self.ssh_url,
            web_url: self.html_url,
            updated_at: self.updated_at,
            stars: self.stargazers_count,
            language: self.language.filter(|l| !l.is_empty()),
        }
    }
}

#[derive(Deserialize)]
struct ThreadBody {
    id: String,
    reason: String,
    updated_at: String,
    subject: ThreadSubject,
    repository: Option<ThreadRepository>,
}

#[derive(Deserialize)]
struct ThreadRepository {
    full_name: String,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct ThreadSubject {
    title: String,
    url: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

#[cfg(test)]
mod tests {
    use super::next_link;

    #[test]
    fn finds_the_next_page_link() {
        let link = r#"<https://api.github.com/user/repos?page=3>; rel="next", <https://api.github.com/user/repos?page=9>; rel="last""#;
        assert_eq!(
            next_link(link).as_deref(),
            Some("https://api.github.com/user/repos?page=3")
        );
        assert_eq!(
            next_link(r#"<https://api.github.com/user/repos?page=1>; rel="prev""#),
            None
        );
    }
}

/// One entry of `issues/N/events`.
#[derive(Deserialize)]
struct IssueEvent {
    event: String,
    actor: Option<Login>,
    created_at: String,
    label: Option<Named>,
    assignee: Option<Login>,
    requested_reviewer: Option<Login>,
    requested_team: Option<Named>,
    milestone: Option<Titled>,
    rename: Option<Rename>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct Titled {
    title: String,
}

#[derive(Deserialize)]
struct Rename {
    from: String,
    to: String,
}

impl IssueEvent {
    fn into_event(self) -> Option<TimelineEvent> {
        let login = |who: Option<Login>| who.map_or_default(|w| w.login);
        let kind = match self.event.as_str() {
            "labeled" => EventKind::Labeled(self.label?.name),
            "unlabeled" => EventKind::Unlabeled(self.label?.name),
            "assigned" => EventKind::Assigned(login(self.assignee)),
            "unassigned" => EventKind::Unassigned(login(self.assignee)),
            "review_requested" => EventKind::ReviewRequested(
                self.requested_reviewer
                    .map(|r| r.login)
                    .or_else(|| self.requested_team.map(|t| t.name))?,
            ),
            "milestoned" => EventKind::Milestoned(self.milestone?.title),
            "demilestoned" => EventKind::Demilestoned(self.milestone?.title),
            "renamed" => {
                let rename = self.rename?;
                EventKind::Renamed {
                    from: rename.from,
                    to: rename.to,
                }
            }
            "closed" => EventKind::Closed,
            "reopened" => EventKind::Reopened,
            "merged" => EventKind::Merged,
            "head_ref_force_pushed" => EventKind::ForcePushed,
            "head_ref_deleted" => EventKind::BranchDeleted,
            "locked" => EventKind::Locked,
            "unlocked" => EventKind::Unlocked,
            _ => return None,
        };
        Some(TimelineEvent {
            actor: login(self.actor),
            created_at: self.created_at,
            kind,
        })
    }
}

#[derive(Deserialize)]
struct WorkflowList {
    workflows: Vec<WorkflowBody>,
}

#[derive(Deserialize)]
struct WorkflowBody {
    id: u64,
    name: String,
    path: String,
    state: String,
}
