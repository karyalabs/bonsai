//! GitLab.com and self-managed GitLab: OAuth with PKCE through a loopback
//! redirect, or a personal access token, and REST v4.

use std::fmt::Write as _;

use futures::stream::{self, StreamExt as _};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Account, AssetUpload, AttachTo, BoxFuture, Capabilities, ChangedFile, ChangedFiles, Check,
    CheckState, CiArtifact, CiRun, Comment, DraftComment, Error, EventKind, FileBody, FileChange,
    HttpClient, InvolvedPull, Involvement, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, KeyUse,
    Label, LineComment, LineTarget, MergeMethod, MergeOptions, Method, Milestone, NewIssue,
    NewPullRequest, NewRelease, NewRepository, Notification, NotificationPoll, NotificationSubject,
    Page, PendingApproval, Person, Provider, ProviderKind, PullCommit, PullCommits, PullRequest,
    Release, ReleaseAsset, ReleaseEdit, RemoteRepository, RepositoryQuery, RepositoryScope,
    Request, Response, Result, ReviewState, Reviewer, ReviewerStatus, RunInputs, StateFilter,
    TimelineEvent, Verdict, Workflow, draft_title, form_encode,
    github::next_link,
    oauth::Tokens,
    path_on_host, percent_encode,
    token::{Expiry, TokenInfo, TokenKind},
    types::{image_bytes, image_request},
};

mod readiness;

const PER_PAGE: u32 = 50;
/// The most pages of one long list that are read, at 100 a page.
const MAX_PAGES: usize = 10;
/// How many notes' emoji reactions are read at once.
const REACTIONS_AT_ONCE: usize = 8;
/// The first GitLab whose `bulk_publish` takes `reviewer_state`, to request
/// changes. An older one ignores it.
const REQUEST_CHANGES_SINCE: (u32, u32) = (19, 2);
/// The first GitLab whose `bulk_publish` takes `ids`, to publish only some
/// draft notes. An older one ignores it and publishes them all.
const PUBLISH_SOME_SINCE: (u32, u32) = (19, 7);
/// The scopes Bonsai asks for: the API (projects, create) and Git over HTTPS.
pub const SCOPES: &str = "api read_user write_repository";

pub struct GitLab<C> {
    client: C,
    host: String,
    api: String,
}

impl<C: HttpClient> GitLab<C> {
    /// gitlab.com.
    pub fn new(client: C) -> Self {
        Self::self_managed(client, "gitlab.com")
    }

    /// A self-managed instance, such as `gitlab.example.com`.
    pub fn self_managed(client: C, host: &str) -> Self {
        let host = host.trim_end_matches('/').to_ascii_lowercase();
        Self {
            client,
            api: format!("https://{host}/api/v4"),
            host,
        }
    }

    /// The account's pending to-dos, the newest 100, as notifications.
    async fn pending_todos(&self, token: &str) -> Result<Vec<Notification>> {
        let url = format!("{}/todos?state=pending&per_page=100", self.api);
        let response = self.send(Request::get(url), Some(token)).await?;
        let todos: Vec<TodoBody> = self.parse(&response.body)?;
        Ok(todos
            .into_iter()
            .map(|todo| {
                let subject = match todo.target_type.as_str() {
                    "MergeRequest" => NotificationSubject::PullRequest,
                    "Issue" => NotificationSubject::Issue,
                    "Commit" => NotificationSubject::Commit,
                    _ => NotificationSubject::Other,
                };
                let target = todo.target.unwrap_or_default();
                let number = match subject {
                    NotificationSubject::PullRequest | NotificationSubject::Issue => target.iid,
                    _ => None,
                };
                let title = target
                    .title
                    .filter(|title| !title.is_empty())
                    .unwrap_or(todo.body);
                let repository = todo.project.map(|project| project.path_with_namespace);
                let repository_url = repository
                    .as_ref()
                    .map(|path| format!("https://{}/{path}", self.host));
                Notification {
                    id: todo.id.to_string(),
                    title,
                    subject,
                    number,
                    reason: crate::types::reason_text(&todo.action_name),
                    web_url: todo.target_url,
                    updated_at: todo.updated_at,
                    repository,
                    repository_url,
                }
            })
            .collect())
    }

    /// The page to open in the browser to sign in. The user returns to
    /// `redirect_uri` (a loopback address) with `code` and `state`.
    #[must_use]
    pub fn authorize_url(&self, client_id: &str, redirect_uri: &str, pkce: &crate::Pkce) -> String {
        format!(
            "https://{}/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&state={}&scope={}&code_challenge={}&code_challenge_method=S256",
            self.host,
            percent_encode(client_id),
            percent_encode(redirect_uri),
            percent_encode(&pkce.state),
            percent_encode(SCOPES),
            percent_encode(&pkce.challenge),
        )
    }

    /// Exchanges the code from the redirect for tokens.
    pub async fn exchange_code(
        &self,
        client_id: &str,
        redirect_uri: &str,
        code: &str,
        verifier: &str,
    ) -> Result<Tokens> {
        self.token(&[
            ("client_id", client_id),
            ("code", code),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ])
        .await
    }

    /// Trades a refresh token for a new access token; GitLab's expire after
    /// two hours.
    pub async fn refresh(
        &self,
        client_id: &str,
        redirect_uri: &str,
        refresh: &str,
    ) -> Result<Tokens> {
        self.token(&[
            ("client_id", client_id),
            ("refresh_token", refresh),
            ("grant_type", "refresh_token"),
            ("redirect_uri", redirect_uri),
        ])
        .await
    }

    async fn token(&self, fields: &[(&str, &str)]) -> Result<Tokens> {
        let response = self
            .send(
                Request::post(
                    format!("https://{}/oauth/token", self.host),
                    form_encode(fields),
                )
                .header("Content-Type", "application/x-www-form-urlencoded"),
                None,
            )
            .await?;
        self.parse(&response.body)
    }

    /// Like [`Self::send`], but writes the body to `dest`.
    async fn download(&self, request: Request, token: &str, dest: &std::path::Path) -> Result<()> {
        let asked = Asked::of(&request);
        let request = request
            .header("Accept", "*/*")
            .header("User-Agent", "Bonsai")
            .header("Authorization", format!("Bearer {token}"));
        let response = self
            .client
            .download(request, dest)
            .await
            .map_err(|message| Error::Network {
                host: self.host.clone(),
                message,
            })?;
        if response.is_success() {
            return Ok(());
        }
        match self.error(&response) {
            Error::Unauthorized(_) if !token_refused(&response.body) => {
                Err(self.refused_or_expired(&asked, token).await)
            }
            error => Err(error),
        }
    }

    /// Sends `request`, and tells a 401 that refuses what was asked from
    /// one that refuses the token. GitLab answers 401 for both, with the
    /// same body: a merge the account isn't allowed to make, say, as much
    /// as a token that expired. Its own advice is to ask who the token
    /// belongs to (see [`Self::refused_or_expired`]).
    ///
    /// A 401 whose body says the token itself is no good (OAuth's
    /// `"error":"invalid_token"`, as for one that expired) is the
    /// sign-in's at once, with no need to ask.
    async fn send(&self, request: Request, token: Option<&str>) -> Result<Response> {
        let asked = Asked::of(&request);
        let response = self.send_unread(request, token).await?;
        if response.is_success() {
            return Ok(response);
        }
        match (self.error(&response), token) {
            (Error::Unauthorized(_), Some(token))
                if !self.asks_who(&asked) && !token_refused(&response.body) =>
            {
                Err(self.refused_or_expired(&asked, token).await)
            }
            (error, _) => Err(error),
        }
    }

    /// Whether `asked` is itself the question of who the token belongs
    /// to, or one about the token: a 401 there is about the token.
    fn asks_who(&self, asked: &Asked) -> bool {
        let path = asked.url.split('?').next().unwrap_or_default();
        path == format!("{}/user", self.api)
            || path == format!("{}/personal_access_tokens/self", self.api)
            || !path.starts_with(&format!("{}/", self.api))
    }

    /// Why GitLab answered `asked` with 401: because the token is no
    /// longer good, or because the account may not do what was asked.
    /// The token is tried on `GET /user`, as GitLab's REST API
    /// troubleshooting says to: 200 there is a token that works (403 one
    /// that works and can't read the user), so the 401 was about the
    /// request; 401 there is a token that doesn't. An answer that says
    /// neither (the network's trouble, a rate limit, the host's own) is
    /// passed on as it is, rather than guessed at.
    async fn refused_or_expired(&self, asked: &Asked, token: &str) -> Error {
        let who = Request::get(format!("{}/user", self.api));
        match self.send_as_is(who, Some(token)).await {
            Err(error) if error.is_no_answer() => error,
            Ok(_) | Err(_) => Error::Rejected(asked.refusal(&self.host)),
        }
    }

    /// Sends `request` and reads any 401 as the sign-in's.
    async fn send_as_is(&self, request: Request, token: Option<&str>) -> Result<Response> {
        let response = self.send_unread(request, token).await?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(self.error(&response))
        }
    }

    /// Sends `request`, and gives back whatever GitLab answered: only no
    /// answer at all is an error.
    async fn send_unread(&self, request: Request, token: Option<&str>) -> Result<Response> {
        let mut request = request
            .header("Accept", "application/json")
            .header("User-Agent", "Bonsai");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        // A file body, such as a release asset, streams from disk.
        let sent = if request.file.is_some() {
            self.client.upload(request)
        } else {
            self.client.send(request)
        };
        sent.await.map_err(|message| Error::Network {
            host: self.host.clone(),
            message,
        })
    }

    /// Every page of a list from `first`, following `Link: rel="next"` for
    /// up to [`MAX_PAGES`] pages, and only while it stays on this account's
    /// API, so the token never goes to another host.
    async fn pages(&self, token: &str, first: String) -> Result<Vec<Response>> {
        Ok(self.pages_and_more(token, first).await?.0)
    }

    /// [`Self::pages`], and whether the list goes on past the pages
    /// read.
    async fn pages_and_more(&self, token: &str, first: String) -> Result<(Vec<Response>, bool)> {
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
        Ok((pages, url.is_some()))
    }

    /// An oldest-first list from `first`, read a page at a time: see
    /// [`crate::http::newest_pages`].
    async fn newest_pages<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        first: String,
    ) -> Result<Vec<T>> {
        let prefix = format!("{}/", self.api);
        let pages = crate::http::newest_pages(first, &prefix, MAX_PAGES, |url| {
            self.send(Request::get(url), Some(token))
        })
        .await?;
        let mut items = Vec::new();
        for page in pages {
            items.extend(self.parse::<Vec<T>>(&page.body)?);
        }
        Ok(items)
    }

    fn error(&self, response: &Response) -> Error {
        match response.status {
            401 => Error::Unauthorized(self.host.clone()),
            429 => Error::RateLimited(
                "GitLab".to_owned(),
                crate::http::retry_at(response, Some("ratelimit-reset"), crate::token::now()),
            ),
            404 => Error::NotFound,
            403 if insufficient_scope(&response.body).is_some() => Error::MissingScope {
                host: self.host.clone(),
                scopes: insufficient_scope(&response.body).unwrap_or_default(),
            },
            // 405 and 406 are how GitLab refuses a merge.
            400 | 403 | 405 | 406 | 409 | 422 => serde_json::from_slice::<Value>(&response.body)
                .ok()
                .and_then(|body| describe(&body))
                .map_or_else(|| self.status(response.status), Error::Rejected),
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

    async fn list(
        &self,
        token: &str,
        scope: &RepositoryScope,
        query: &RepositoryQuery,
    ) -> Result<Page<RemoteRepository>> {
        let search = query.search.trim();
        let url = if let Some(cursor) = &query.cursor {
            if !cursor.starts_with(&format!("{}/", self.api)) {
                return Err(Error::Rejected(
                    "That page link is not from GitLab.".to_owned(),
                ));
            }
            cursor.clone()
        } else {
            let recent = format!("order_by=last_activity_at&sort=desc&per_page={PER_PAGE}");
            let mut url = match scope {
                RepositoryScope::Mine => format!("{}/projects?membership=true&{recent}", self.api),
                RepositoryScope::Starred => format!("{}/projects?starred=true&{recent}", self.api),
                RepositoryScope::Everywhere if search.is_empty() => {
                    return Ok(Page {
                        items: Vec::new(),
                        next: None,
                    });
                }
                // Every project the account can see, most starred first:
                // `similarity` would keep to the account's own projects.
                RepositoryScope::Everywhere => format!(
                    "{}/projects?order_by=star_count&sort=desc&per_page={PER_PAGE}",
                    self.api
                ),
                RepositoryScope::Organization(group) => format!(
                    "{}/groups/{}/projects?include_subgroups=true&{recent}",
                    self.api,
                    percent_encode(group)
                ),
            };
            if !search.is_empty() {
                if *scope == RepositoryScope::Mine {
                    url.push_str("&search_namespaces=true");
                }
                url.push_str("&search=");
                url.push_str(&percent_encode(search));
            }
            url
        };
        let response = self.send(Request::get(url), Some(token)).await?;
        let projects: Vec<Project> = self.parse(&response.body)?;
        Ok(Page {
            items: projects.into_iter().map(Project::into_remote).collect(),
            next: response.header("link").and_then(next_link),
        })
    }

    async fn namespace_id(&self, token: &str, path: &str) -> Result<u64> {
        let response = self
            .send(
                Request::get(format!("{}/namespaces/{}", self.api, percent_encode(path))),
                Some(token),
            )
            .await?;
        Ok(self.parse::<Namespace>(&response.body)?.id)
    }
}

/// What the merge endpoint is sent: the project decides merge commit or
/// fast-forward, so a request can only ask to squash.
fn merge_body(options: &MergeOptions) -> Value {
    let squash = options.method == MergeMethod::Squash;
    let mut body = json!({ "squash": squash });
    if options.writes_commit()
        && let Some(message) = options.full_message()
    {
        let field = if squash {
            "squash_commit_message"
        } else {
            "merge_commit_message"
        };
        body[field] = json!(message);
    }
    // Left out, the merge request's own "Delete source branch"
    // (`force_remove_source_branch`) decides.
    if let Some(delete) = options.delete_branch {
        body["should_remove_source_branch"] = json!(delete);
    }
    if let Some(sha) = &options.expected_head {
        body["sha"] = json!(sha);
    }
    body
}

/// GitLab's 409 for a `sha` that is no longer the source branch's head.
fn head_moved(error: Error) -> Error {
    match error {
        Error::Rejected(message) if message.contains("SHA does not match") => Error::HeadMoved,
        other => other,
    }
}

/// What a request asked for, kept to say what was refused.
struct Asked {
    method: Method,
    url: String,
}

impl Asked {
    fn of(request: &Request) -> Self {
        Self {
            method: request.method,
            url: request.url.clone(),
        }
    }

    /// What to say when `host` refused this with 401 though the token
    /// works: what the account may not do, and that signing in again
    /// won't help.
    fn refusal(&self, host: &str) -> String {
        let path = self.url.split('?').next().unwrap_or_default();
        let in_merge_request = path.contains("/merge_requests/");
        let what = if in_merge_request && path.ends_with("/merge") {
            // Refused when the account may not merge into the target
            // branch.
            "merge this merge request: it may not have the role the target branch asks for"
        } else if in_merge_request && path.ends_with("/approve") {
            "approve this merge request"
        } else if in_merge_request && path.ends_with("/unapprove") {
            "take back an approval of this merge request"
        } else if in_merge_request && path.ends_with("/reset_approvals") {
            "reset this merge request's approvals"
        } else if self.method == Method::Get {
            "read this"
        } else {
            "do this"
        };
        format!(
            "{host} doesn't allow this account to {what}. The sign-in itself still works, so signing in again won't change it."
        )
    }
}

/// Why GitLab won't merge, in words: it answers `405 Method Not Allowed`
/// for a merge request it can't merge as it is, and puts the status in
/// front of what it says otherwise, as in `406 Branch cannot be merged`.
fn merge_refusal(error: Error) -> Error {
    let Error::Rejected(message) = error else {
        return error;
    };
    let words = message
        .split_once(' ')
        .filter(|(status, _)| status.len() == 3 && status.bytes().all(|b| b.is_ascii_digit()))
        .map_or(message.as_str(), |(_, words)| words)
        .trim();
    Error::Rejected(if words.eq_ignore_ascii_case("Method Not Allowed") {
        "GitLab won't merge this merge request as it is: it may be a draft, closed, still being checked, or waiting on its pipeline, approvals or conversations."
            .to_owned()
    } else {
        words.to_owned()
    })
}

/// The scopes, any one of them, that GitLab's `insufficient_scope` refusal
/// says would allow the request: `{"error": "insufficient_scope",
/// "scope": "api read_api"}`.
/// Whether a 401's `body` says the token itself is no good: OAuth's
/// `"error":"invalid_token"`, which GitLab answers for a token that
/// expired or was revoked, and never for a request the account may not
/// make.
fn token_refused(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .is_ok_and(|body| body.get("error").and_then(Value::as_str) == Some("invalid_token"))
}

fn insufficient_scope(body: &[u8]) -> Option<Vec<String>> {
    let body: Value = serde_json::from_slice(body).ok()?;
    (body.get("error")?.as_str()? == "insufficient_scope").then_some(())?;
    let scopes = crate::token::scope_list(body.get("scope")?.as_str()?);
    (!scopes.is_empty()).then_some(scopes)
}

/// What Bonsai can't do with these scopes, and the token's details.
fn gitlab_token_info(kind: TokenKind, scopes: Vec<String>, expiry: Expiry) -> TokenInfo {
    TokenInfo {
        kind,
        shortfalls: crate::token::gitlab_shortfalls(&scopes),
        scopes: Some(scopes),
        expiry,
        note: None,
    }
}

/// GitLab's `message` is a string, or an object of field errors such as
/// `{"name": ["has already been taken"]}`.
fn describe(body: &Value) -> Option<String> {
    let message = body
        .get("message")
        .or_else(|| body.get("error_description"))
        .or_else(|| body.get("error"))?;
    match message {
        Value::String(text) => Some(text.clone()),
        Value::Object(fields) => Some(
            fields
                .iter()
                .map(|(field, problems)| {
                    let problems = match problems {
                        Value::Array(list) => list
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", "),
                        other => other.to_string(),
                    };
                    format!("{field} {problems}")
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
        other => Some(other.to_string()),
    }
}

impl<C: HttpClient> Provider for GitLab<C> {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GitLab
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
                kind: ProviderKind::GitLab,
                host: self.host.clone(),
                api_url: self.api.clone(),
                username: user.username,
                display_name: user.name.filter(|n| !n.is_empty()),
                avatar_url: user.avatar_url,
            })
        })
    }

    /// An access token (personal, project or group) describes itself at
    /// `personal_access_tokens/self`; an OAuth token at `/oauth/token/info`.
    fn token_info<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<TokenInfo>> {
        Box::pin(async move {
            let own = self
                .send(
                    Request::get(format!("{}/personal_access_tokens/self", self.api)),
                    Some(token),
                )
                .await;
            match own {
                Ok(response) => {
                    let body: AccessTokenBody = self.parse(&response.body)?;
                    let expiry = match body.expires_at.as_deref() {
                        None => Expiry::Never,
                        // A date Bonsai can't read isn't "never".
                        Some(date) => {
                            crate::token::parse_date(date).map_or(Expiry::Unknown, Expiry::At)
                        }
                    };
                    return Ok(gitlab_token_info(TokenKind::Personal, body.scopes, expiry));
                }
                Err(error @ (Error::Network { .. } | Error::RateLimited(..))) => {
                    return Err(error);
                }
                // Not an access token: an OAuth one, perhaps.
                Err(_) => {}
            }
            let oauth = self
                .send(
                    Request::get(format!("https://{}/oauth/token/info", self.host)),
                    Some(token),
                )
                .await;
            match oauth {
                Ok(response) => {
                    let body: OAuthInfoBody = self.parse(&response.body)?;
                    let expiry = match body.expires_in {
                        Some(seconds) => Expiry::At(crate::token::now() + seconds),
                        None => Expiry::Never,
                    };
                    Ok(gitlab_token_info(TokenKind::OAuth, body.scope, expiry))
                }
                Err(error @ (Error::Network { .. } | Error::RateLimited(..))) => Err(error),
                Err(_) => Ok(TokenInfo {
                    note: Some("GitLab didn't report this token's scopes.".to_owned()),
                    ..TokenInfo::unknown(ProviderKind::GitLab)
                }),
            }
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
                    Request::get(format!(
                        "{}/groups?min_access_level=10&order_by=path&per_page=100",
                        self.api
                    )),
                    Some(token),
                )
                .await?;
            let groups: Vec<ProjectNamespace> = self.parse(&response.body)?;
            Ok(groups.into_iter().map(|g| g.full_path).collect())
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
            let response = self
                .send(
                    Request::get(format!(
                        "{}/projects/{}",
                        self.api,
                        percent_encode(full_name)
                    )),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Project>(&response.body)?.into_remote())
        })
    }

    fn create_repository<'a>(
        &'a self,
        token: &'a str,
        new: &'a NewRepository,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let mut body = json!({
                "name": new.name,
                "path": new.name,
                "description": new.description,
                "visibility": if new.private { "private" } else { "public" },
                "initialize_with_readme": false,
            });
            if let Some(group) = &new.owner {
                body["namespace_id"] = json!(self.namespace_id(token, group).await?);
            }
            let response = self
                .send(
                    Request::post(format!("{}/projects", self.api), body.to_string())
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Project>(&response.body)?.into_remote())
        })
    }

    fn git_username(&self, _: &Account) -> String {
        "oauth2".to_owned()
    }

    fn pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<PullRequest>>> {
        Box::pin(async move {
            // "closed" leaves out merged ones, so Closed reads everything
            // and keeps what isn't open.
            let state = match query.state {
                StateFilter::Open => "opened",
                StateFilter::Closed | StateFilter::All => "all",
            };
            let first = format!(
                "{}/merge_requests?state={state}&order_by=updated_at&sort=desc&per_page={PER_PAGE}{}",
                self.project_url(full_name),
                search_params(query, true)
            );
            let url = self.page_url(first, query.cursor.as_ref())?;
            let response = self.send(Request::get(url), Some(token)).await?;
            let requests: Vec<MergeRequest> = self.parse(&response.body)?;
            Ok(Page {
                items: requests
                    .into_iter()
                    .map(MergeRequest::into_pull_request)
                    .filter(|pull| query.state.keeps(pull.state))
                    .collect(),
                next: response.header("link").and_then(next_link),
            })
        })
    }

    fn pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            let response = self.send(Request::get(url), Some(token)).await?;
            Ok(self
                .parse::<MergeRequest>(&response.body)?
                .into_pull_request())
        })
    }

    fn issues<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<Issue>>> {
        Box::pin(async move {
            let state = match query.state {
                StateFilter::Open => "opened",
                StateFilter::Closed => "closed",
                StateFilter::All => "all",
            };
            let first = format!(
                "{}/issues?state={state}&order_by=updated_at&sort=desc&per_page={PER_PAGE}{}",
                self.project_url(full_name),
                search_params(query, false)
            );
            let url = self.page_url(first, query.cursor.as_ref())?;
            let response = self.send(Request::get(url), Some(token)).await?;
            let issues: Vec<IssueBody> = self.parse(&response.body)?;
            Ok(Page {
                items: issues.into_iter().map(IssueBody::into_issue).collect(),
                next: response.header("link").and_then(next_link),
            })
        })
    }

    fn searches_items(&self, _: ItemKind) -> bool {
        true
    }

    fn create_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewPullRequest,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            let title = if new.draft {
                format!("Draft: {}", new.title)
            } else {
                new.title.clone()
            };
            let mut body = json!({
                "source_branch": new.head,
                "target_branch": new.base,
                "title": title,
                "description": new.body,
            });
            // From a fork, the merge request is made in the fork and aimed
            // at the project by its numeric id.
            let source = match &new.head_repo {
                Some(fork) => {
                    let response = self
                        .send(Request::get(self.project_url(full_name)), Some(token))
                        .await?;
                    let target: ProjectId = self.parse(&response.body)?;
                    body["target_project_id"] = json!(target.id);
                    fork.as_str()
                }
                None => full_name,
            };
            let response = self
                .send(
                    Request::post(
                        format!("{}/merge_requests", self.project_url(source)),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self
                .parse::<MergeRequest>(&response.body)?
                .into_pull_request())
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
            // Newest first, so a long conversation that runs past the
            // pages read keeps its latest; turned around below.
            let url = format!(
                "{}/{}/{number}/notes?sort=desc&order_by=created_at&per_page=100",
                self.project_url(full_name),
                item_path(kind)
            );
            let mut notes = Vec::new();
            for page in self.pages(token, url).await? {
                notes.extend(self.parse::<Vec<Note>>(&page.body)?);
            }
            let comments: Vec<Comment> = notes
                .into_iter()
                .rev()
                // System notes are GitLab's own ("added 1 commit").
                // Line comments show in Files.
                .filter(|note| !note.system && note.position.is_none())
                .map(Note::into_comment)
                .collect();
            // Notes don't carry their emoji reactions; each one's are read
            // on its own, and a note whose reactions can't be read shows
            // none.
            Ok(stream::iter(comments)
                .map(|mut comment| async move {
                    if !comment.id.is_empty()
                        && let Ok(awards) = self
                            .awards(token, full_name, kind, number, &comment.id)
                            .await
                    {
                        comment.reactions = crate::types::count_reactions(
                            awards.iter().filter_map(|award| reaction_of(&award.name)),
                        );
                    }
                    comment
                })
                .buffered(REACTIONS_AT_ONCE)
                .collect()
                .await)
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
            let body = merge_body(options);
            self.send(
                Request::put(
                    format!(
                        "{}/merge_requests/{number}/merge",
                        self.project_url(full_name)
                    ),
                    body.to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await
            .map_err(head_moved)
            .map_err(merge_refusal)?;
            Ok(None)
        })
    }

    fn create_issue<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewIssue,
    ) -> BoxFuture<'a, Result<Issue>> {
        Box::pin(async move {
            let body = json!({ "title": new.title, "description": new.body });
            let response = self
                .send(
                    Request::post(
                        format!("{}/issues", self.project_url(full_name)),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<IssueBody>(&response.body)?.into_issue())
        })
    }

    fn supports_releases(&self) -> bool {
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
                "description": new.body,
            });
            let response = self
                .send(
                    Request::post(
                        format!("{}/releases", self.project_url(full_name)),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let release: ReleaseBody = self.parse(&response.body)?;
            Ok(self.release(full_name, release))
        })
    }

    fn releases<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Release>>> {
        Box::pin(async move {
            let url = format!("{}/releases?per_page=30", self.project_url(full_name));
            let response = self.send(Request::get(url), Some(token)).await?;
            let releases: Vec<ReleaseBody> = self.parse(&response.body)?;
            Ok(releases
                .into_iter()
                .map(|release| self.release(full_name, release))
                .collect())
        })
    }

    fn delete_release<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        release: &'a Release,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!(
                "{}/releases/{}",
                self.project_url(full_name),
                percent_encode(&release.tag)
            );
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
            let url = format!(
                "{}/releases/{}",
                self.project_url(full_name),
                percent_encode(&release.tag)
            );
            let body = json!({ "name": edit.name, "description": edit.body });
            let response = self
                .send(
                    Request::put(url, body.to_string()).header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let updated: ReleaseBody = self.parse(&response.body)?;
            Ok(self.release(full_name, updated))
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
            if verdict == Verdict::RequestChanges {
                let version = self.version(token).await?;
                self.check_request_changes(&version)?;
                let mr_url = format!("{}/merge_requests/{number}", self.project_url(full_name));
                if self
                    .publishes_other_drafts(token, &mr_url, &version)
                    .await?
                {
                    return Err(other_drafts());
                }
                // With no draft notes named, only the review state and the
                // summary note are sent.
                return self
                    .publish_drafts(token, full_name, number, &[], Some(body))
                    .await;
            }
            self.approve(token, full_name, number, body).await
        })
    }

    // GitLab 19.2 and later; an older one is told apart when it's asked.
    fn can_request_changes(&self) -> bool {
        true
    }

    fn can_comment_on_line_ranges(&self) -> bool {
        true
    }

    fn submit_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        _: &'a str,
        verdict: Option<Verdict>,
        body: &'a str,
        comments: &'a [DraftComment],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let requests_changes = verdict == Some(Verdict::RequestChanges);
            let mr_url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            if requests_changes || !comments.is_empty() {
                let version = self.version(token).await?;
                if requests_changes {
                    self.check_request_changes(&version)?;
                }
                // Publishing would send this account's other pending draft
                // notes too: the comments go one by one instead, and a
                // request for changes, which only publishing makes, waits.
                if self
                    .publishes_other_drafts(token, &mr_url, &version)
                    .await?
                {
                    if requests_changes {
                        return Err(other_drafts());
                    }
                    return self
                        .review_one_by_one(token, full_name, number, verdict, body, comments)
                        .await;
                }
            }
            // Draft notes are seen only by their author until they are all
            // published together, as one review.
            let mut drafts = Vec::with_capacity(comments.len());
            if !comments.is_empty() {
                let refs = self.diff_refs(token, &mr_url).await?;
                for comment in comments {
                    let created = self
                        .send(
                            Request::post(
                                format!("{mr_url}/draft_notes"),
                                json!({
                                    "note": comment.body,
                                    "position": position(&refs, &comment.target),
                                })
                                .to_string(),
                            )
                            .header("Content-Type", "application/json"),
                            Some(token),
                        )
                        .await;
                    match created {
                        Ok(response) => drafts.push(self.parse::<DraftNote>(&response.body)?.id),
                        // A GitLab too old for draft notes gets the comments
                        // one by one.
                        Err(Error::NotFound) if drafts.is_empty() => {
                            return self
                                .review_one_by_one(
                                    token, full_name, number, verdict, body, comments,
                                )
                                .await;
                        }
                        Err(error) => {
                            self.discard_drafts(token, &mr_url, &drafts).await;
                            return Err(error);
                        }
                    }
                }
            }
            if !drafts.is_empty() || requests_changes {
                let summary = requests_changes.then_some(body);
                if let Err(error) = self
                    .publish_drafts(token, full_name, number, &drafts, summary)
                    .await
                {
                    self.discard_drafts(token, &mr_url, &drafts).await;
                    return Err(error);
                }
            }
            // The line comments are published by now: a failure from here
            // on says so, so they aren't sent again.
            match verdict {
                Some(Verdict::RequestChanges) => Ok(()),
                Some(Verdict::Approve) => self.approve(token, full_name, number, body).await,
                None if body.trim().is_empty() => Ok(()),
                None => self
                    .add_comment(token, full_name, ItemKind::PullRequest, number, body)
                    .await
                    .map(|_| ()),
            }
            .map_err(|error| Error::after_sending(comments.len(), error))
        })
    }

    fn can_upload_attachments(&self, _to: AttachTo) -> bool {
        true
    }

    // The default maximum attachment size (Admin > Settings > Account and
    // limit), and GitLab.com's.
    fn attachment_limit(&self) -> Option<u64> {
        Some(100 * 1024 * 1024)
    }

    // A project upload (`POST /projects/:id/uploads`) needs no pull request
    // or issue, and answers with the Markdown to show it.
    fn upload_attachment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _to: AttachTo,
        file: AssetUpload,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let body = FileBody::Multipart {
                field: "file".to_owned(),
                file_name: file.name,
                content_type: file.content_type,
                path: file.path,
            };
            let response = self
                .send(
                    Request::post(
                        format!("{}/uploads", self.project_url(full_name)),
                        Vec::new(),
                    )
                    .file(body),
                    Some(token),
                )
                .await?;
            let upload: UploadBody = self.parse(&response.body)?;
            Ok(upload.markdown)
        })
    }

    // An upload's page (`/group/project/uploads/<secret>/<name>`, or
    // `/-/project/<id>/uploads/…`) needs a browser's sign-in on a private
    // project; the API serves the same file to a token (GitLab 17.4).
    // Anything else on the host is read as anyone can, without the token:
    // the address is whatever a comment's author wrote.
    fn fetch_image<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        url: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let Some(path) = path_on_host(url, &self.host) else {
                return Err(Error::NotFound);
            };
            let request = match self.upload_api_url(full_name, path) {
                Some(api) => self.send(image_request(api), Some(token)),
                None => self.send(image_request(url), None),
            };
            image_bytes(request.await?.body)
        })
    }

    fn can_upload_release_assets(&self) -> bool {
        true
    }

    // GitLab keeps a release's files elsewhere and links them: the file
    // goes to the project's generic package registry, in a package named
    // for the project at the tag's version, and the release links to it.
    fn upload_release_asset<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        release: &'a Release,
        file: AssetUpload,
    ) -> BoxFuture<'a, Result<ReleaseAsset>> {
        Box::pin(async move {
            let project = self.project_url(full_name);
            let package = package_part(full_name.rsplit('/').next().unwrap_or(full_name));
            let version = package_part(&release.tag);
            let file_name = package_part(&file.name);
            let package_url = format!(
                "{project}/packages/generic/{}/{}/{}",
                percent_encode(&package),
                percent_encode(&version),
                percent_encode(&file_name)
            );
            self.send(
                Request::put(package_url.clone(), Vec::new())
                    .header("Content-Type", file.content_type.clone())
                    .file(FileBody::Raw(file.path)),
                Some(token),
            )
            .await?;
            let response = self
                .send(
                    Request::post(
                        format!(
                            "{project}/releases/{}/assets/links",
                            percent_encode(&release.tag)
                        ),
                        json!({
                            "name": file.name,
                            "url": package_url,
                            "link_type": "package",
                        })
                        .to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let link: ReleaseLink = self.parse(&response.body)?;
            Ok(ReleaseAsset {
                name: link.name,
                url: link.url,
                size: None,
                downloads: None,
            })
        })
    }

    fn can_react(&self) -> bool {
        true
    }

    fn toggle_reaction<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        id: &'a str,
        content: &'a str,
        me: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let name = award_name(content)
                .ok_or_else(|| Error::Rejected(format!("GitLab has no {content} reaction.")))?;
            let mine = self
                .awards(token, full_name, kind, number, id)
                .await?
                .into_iter()
                .find(|award| {
                    reaction_of(&award.name) == Some(content)
                        && award
                            .user
                            .as_ref()
                            .is_some_and(|user| user.username.eq_ignore_ascii_case(me))
                });
            let url = award_url(&self.project_url(full_name), kind, number, id);
            if let Some(mine) = mine {
                self.send(Request::delete(format!("{url}/{}", mine.id)), Some(token))
                    .await?;
                return Ok(false);
            }
            self.send(
                Request::post(url, json!({ "name": name }).to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(true)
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
                "{}/merge_requests/{number}/discussions?per_page=100",
                self.project_url(full_name)
            );
            let discussions: Vec<Discussion> = self.newest_pages(token, url).await?;
            Ok(discussions
                .into_iter()
                .flat_map(|d| {
                    let id = d.id;
                    d.notes.into_iter().map(move |note| (id.clone(), note))
                })
                .filter(|(_, note)| !note.system)
                .filter_map(|(thread, note)| {
                    let position = note.position?;
                    // A range's first line, when it isn't its last.
                    let start = position
                        .line_range
                        .as_ref()
                        .and_then(|range| range.start.as_ref())
                        .filter(|start| {
                            (start.old_line, start.new_line)
                                != (position.old_line, position.new_line)
                        });
                    let (start_line, old_start_line) = range_start(
                        start.map(|s| (s.old_line, s.new_line)),
                        position.new_line.is_none(),
                    );
                    Some(LineComment {
                        start_line,
                        old_start_line,
                        path: position.new_path.or(position.old_path)?,
                        line: position.new_line,
                        old_line: position
                            .new_line
                            .is_none()
                            .then_some(position.old_line)
                            .flatten(),
                        thread,
                        resolved: note.resolved,
                        comment: Comment {
                            id: crate::types::comment_id(note.id),
                            author: note.author.map_or_default(User::into_person),
                            body: note.body,
                            created_at: note.created_at,
                            reactions: Vec::new(),
                        },
                    })
                })
                .collect())
        })
    }

    fn add_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        _: &'a str,
        target: &'a LineTarget,
        body: &'a str,
    ) -> BoxFuture<'a, Result<LineComment>> {
        Box::pin(async move {
            let mr_url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            let refs = self.diff_refs(token, &mr_url).await?;
            let position = position(&refs, target);
            let response = self
                .send(
                    Request::post(
                        format!("{mr_url}/discussions"),
                        json!({ "body": body, "position": position }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let discussion: Discussion = self.parse(&response.body)?;
            let thread = discussion.id;
            let note = discussion
                .notes
                .into_iter()
                .next()
                .ok_or_else(|| Error::Parse {
                    host: self.host.clone(),
                    message: "a discussion without notes".to_owned(),
                })?;
            let (start_line, old_start_line) = range_start(
                target.start.map(|s| (s.old_line, s.new_line)),
                target.new_line.is_none(),
            );
            Ok(LineComment {
                start_line,
                old_start_line,
                path: target.path.clone(),
                line: target.new_line,
                old_line: target
                    .new_line
                    .is_none()
                    .then_some(target.old_line)
                    .flatten(),
                thread,
                resolved: false,
                comment: Comment {
                    id: crate::types::comment_id(note.id),
                    author: note.author.map_or_default(User::into_person),
                    body: note.body,
                    created_at: note.created_at,
                    reactions: Vec::new(),
                },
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
            let response = self
                .send(
                    Request::post(
                        format!(
                            "{}/merge_requests/{number}/discussions/{}/notes",
                            self.project_url(full_name),
                            percent_encode(thread)
                        ),
                        json!({ "body": body }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Note>(&response.body)?.into_comment())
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
            self.send(
                Request::put(
                    format!(
                        "{}/merge_requests/{number}/discussions/{}?resolved={resolved}",
                        self.project_url(full_name),
                        percent_encode(thread)
                    ),
                    "",
                ),
                Some(token),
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
            let first = format!(
                "{}/merge_requests/{number}/diffs?per_page=100",
                self.project_url(full_name)
            );
            let mut url = Some(first.clone());
            // 100 a page, every page up to the most that are read.
            let mut diffs: Vec<MergeRequestDiff> = Vec::new();
            let mut read = crate::http::PagesRead::default();
            let mut pages = 0;
            let mut unread = None;
            // The host said there was a next page, which wasn't read.
            let mut cut = false;
            while let Some(this) = url.take() {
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
                let page: Vec<MergeRequestDiff> = self.parse(&response.body)?;
                pages += 1;
                // The next page is the `Link` header's, on this
                // account's API only, so the token never goes to another
                // host; or, when that names another address than the one
                // signed in to, the one `X-Next-Page` numbers, or the
                // one after this.
                let numbered = response
                    .header("x-next-page")
                    .and_then(|page| page.trim().parse::<usize>().ok());
                url = match response.header("link").and_then(next_link) {
                    Some(next) if next.starts_with(&format!("{}/", self.api)) => Some(next),
                    Some(_) => Some(crate::http::numbered_page(
                        &first,
                        numbered.unwrap_or(pages + 1),
                    )),
                    None => numbered.map(|page| crate::http::numbered_page(&first, page)),
                }
                .filter(|_| !page.is_empty());
                diffs.extend(page);
                if diffs.len() >= crate::MOST_CHANGED_FILES {
                    break;
                }
            }
            let more =
                cut || unread.is_some() || url.is_some() || diffs.len() > crate::MOST_CHANGED_FILES;
            diffs.truncate(crate::MOST_CHANGED_FILES);
            let files = diffs
                .into_iter()
                .map(|diff| {
                    let (additions, deletions) = crate::count_lines(&diff.diff);
                    ChangedFile {
                        change: if diff.new_file {
                            FileChange::Added
                        } else if diff.deleted_file {
                            FileChange::Removed
                        } else if diff.renamed_file {
                            FileChange::Renamed
                        } else {
                            FileChange::Modified
                        },
                        old_path: diff.renamed_file.then_some(diff.old_path),
                        path: diff.new_path,
                        additions,
                        deletions,
                        patch: (!diff.diff.is_empty()).then_some(diff.diff),
                    }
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
        kind: ItemKind,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<TimelineEvent>>> {
        Box::pin(async move {
            let base = format!(
                "{}/{}/{number}",
                self.project_url(full_name),
                item_path(kind)
            );
            let mut events = Vec::new();
            // Three lists, asked at once.
            let (labels, milestones, states) = futures::join!(
                self.newest_pages::<LabelEvent>(
                    token,
                    format!("{base}/resource_label_events?per_page=100")
                ),
                self.newest_pages::<MilestoneEvent>(
                    token,
                    format!("{base}/resource_milestone_events?per_page=100"),
                ),
                self.newest_pages::<StateEvent>(
                    token,
                    format!("{base}/resource_state_events?per_page=100")
                ),
            );
            let labels = labels?;
            events.extend(labels.into_iter().filter_map(|e| {
                let label = e.label?.name;
                Some(TimelineEvent {
                    actor: e.user.map_or_default(|u| u.username),
                    created_at: e.created_at,
                    kind: if e.action == "remove" {
                        EventKind::Unlabeled(label)
                    } else {
                        EventKind::Labeled(label)
                    },
                })
            }));
            let milestones = milestones?;
            events.extend(milestones.into_iter().filter_map(|e| {
                let title = e.milestone?.title;
                Some(TimelineEvent {
                    actor: e.user.map_or_default(|u| u.username),
                    created_at: e.created_at,
                    kind: if e.action == "remove" {
                        EventKind::Demilestoned(title)
                    } else {
                        EventKind::Milestoned(title)
                    },
                })
            }));
            let states = states?;
            events.extend(states.into_iter().filter_map(|e| {
                let kind = match e.state.as_str() {
                    "closed" => EventKind::Closed,
                    "reopened" => EventKind::Reopened,
                    "merged" => EventKind::Merged,
                    _ => return None,
                };
                Some(TimelineEvent {
                    actor: e.user.map_or_default(|u| u.username),
                    created_at: e.created_at,
                    kind,
                })
            }));
            events.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            Ok(events)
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
                "{}/merge_requests/{number}/commits?per_page=100",
                self.project_url(full_name)
            );
            // GitLab lists the newest first, so the pages read from the
            // start are the newest.
            let mut commits: Vec<MergeRequestCommit> = Vec::new();
            let (pages, more) = self.pages_and_more(token, url).await?;
            for page in pages {
                commits.extend(self.parse::<Vec<MergeRequestCommit>>(&page.body)?);
            }
            let commits = commits
                .into_iter()
                .rev()
                .map(|commit| PullCommit {
                    title: if commit.title.is_empty() {
                        crate::commit_title(&commit.message)
                    } else {
                        commit.title
                    },
                    author: commit.author_name,
                    created_at: commit.authored_date,
                    web_url: commit.web_url,
                    sha: commit.id,
                })
                .collect();
            Ok(PullCommits { commits, more })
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
                "{}/repository/commits/{}/merge_requests?per_page=100",
                self.project_url(full_name),
                percent_encode(sha)
            );
            let requests: Vec<MergeRequest> = match self.send(Request::get(url), Some(token)).await
            {
                Ok(response) => self.parse(&response.body)?,
                // A commit GitLab hasn't seen.
                Err(Error::NotFound) => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
            Ok(requests
                .into_iter()
                .map(MergeRequest::into_pull_request)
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
            let url = format!(
                "{}/repository/commits/{}/statuses?per_page=100",
                self.project_url(full_name),
                percent_encode(sha)
            );
            // Every page: a pipeline of many jobs has more statuses
            // than one holds.
            let mut statuses: Vec<CommitStatus> = Vec::new();
            for page in self.pages(token, url).await? {
                statuses.extend(self.parse::<Vec<CommitStatus>>(&page.body)?);
            }
            Ok(statuses
                .into_iter()
                .map(|status| {
                    let job = status.job();
                    Check {
                        run: job.as_ref().and(status.pipeline_id),
                        job,
                        state: status_state(&status.status),
                        name: status.name,
                        url: status.target_url,
                    }
                })
                .collect())
        })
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
            let project = self.project_url(full_name);
            let url = format!(
                "{project}/pipelines?sha={}&per_page=20",
                percent_encode(sha)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let pipelines: Vec<Pipeline> = self.parse(&response.body)?;
            let failed: Vec<u64> = pipelines
                .iter()
                .filter(|pipeline| matches!(pipeline.status.as_str(), "failed" | "canceled"))
                .map(|pipeline| pipeline.id)
                .collect();
            if failed.is_empty() {
                return Err(Error::Rejected(
                    "No failed pipeline on this commit to run again.".into(),
                ));
            }
            for id in &failed {
                self.send(
                    Request::post(format!("{project}/pipelines/{id}/retry"), ""),
                    Some(token),
                )
                .await?;
            }
            Ok(failed.len())
        })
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
            let url = format!(
                "{}/{}/{number}/notes",
                self.project_url(full_name),
                item_path(kind)
            );
            let response = self
                .send(
                    Request::post(url, json!({ "body": body }).to_string())
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Note>(&response.body)?.into_comment())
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
            let url = format!(
                "{}/{}/{number}",
                self.project_url(full_name),
                item_path(kind)
            );
            let event = if open { "reopen" } else { "close" };
            self.send(
                Request::put(url, json!({ "state_event": event }).to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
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
            let mut body = serde_json::Map::new();
            if let Some(title) = &edit.title {
                body.insert("title".to_owned(), json!(title));
            }
            if let Some(text) = &edit.body {
                body.insert("description".to_owned(), json!(text));
            }
            if let Some(labels) = &edit.labels {
                body.insert("labels".to_owned(), json!(labels.join(",")));
            }
            if let Some(base) = &edit.base {
                body.insert("target_branch".to_owned(), json!(base));
            }
            if body.is_empty() {
                return Ok(());
            }
            let url = format!(
                "{}/{}/{number}",
                self.project_url(full_name),
                item_path(kind)
            );
            self.send(
                Request::put(url, serde_json::Value::Object(body).to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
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
            let usage_type = match usage {
                KeyUse::SignIn => "auth",
                KeyUse::SignInAndSigning => "auth_and_signing",
            };
            self.send(
                Request::post(
                    format!("{}/user/keys", self.api),
                    json!({ "title": title, "key": key, "usage_type": usage_type }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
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
                Involvement::ReviewRequested => {
                    let user = self.current_user(token).await?;
                    format!(
                        "scope=all&reviewer_username={}",
                        percent_encode(&user.username)
                    )
                }
                Involvement::Authored => "scope=created_by_me".to_owned(),
            };
            let url = format!(
                "{}/merge_requests?state=opened&{who}&order_by=updated_at&sort=desc&per_page=50",
                self.api
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let requests: Vec<MergeRequest> = self.parse(&response.body)?;
            Ok(requests
                .into_iter()
                .map(|request| {
                    // `group/project!12`
                    let repository = request
                        .references
                        .as_ref()
                        .and_then(|r| r.full.rsplit_once('!'))
                        .map_or_default(|(project, _)| project.to_owned());
                    InvolvedPull {
                        repository,
                        pull: request.into_pull_request(),
                    }
                })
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
            let mut url = format!("{}/pipelines?per_page=30", self.project_url(full_name));
            if let Some(branch) = branch {
                url = format!("{url}&ref={}", percent_encode(branch));
            }
            let response = self.send(Request::get(url), Some(token)).await?;
            let pipelines: Vec<Pipeline> = self.parse(&response.body)?;
            Ok(pipelines
                .into_iter()
                .map(|pipeline| CiRun {
                    awaiting_approval: false,
                    id: pipeline.id,
                    state: status_state(&pipeline.status),
                    name: pipeline.name.unwrap_or_else(|| "Pipeline".into()),
                    title: format!("Pipeline #{}", pipeline.iid.unwrap_or(pipeline.id)),
                    branch: pipeline.git_ref,
                    sha: pipeline.sha,
                    event: pipeline.source,
                    created_at: pipeline.created_at,
                    url: pipeline.web_url,
                    actor: pipeline.user.map(|user| user.username),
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
                "{}/pipelines/{id}/jobs?per_page=100",
                self.project_url(full_name)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let mut jobs: Vec<PipelineJob> = self.parse(&response.body)?;
            // GitLab lists a pipeline's jobs newest first, the last
            // stage's on top; they were made in the order they run.
            jobs.sort_by_key(|job| job.id.unwrap_or(u64::MAX));
            Ok(jobs
                .into_iter()
                .map(|job| Check {
                    run: None,
                    state: status_state(&job.status),
                    name: job.name,
                    url: job.web_url,
                    job: job.id.map(|id| id.to_string()),
                })
                .collect())
        })
    }

    fn ci_job_log<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _run: u64,
        job: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let url = format!("{}/jobs/{job}/trace", self.project_url(full_name));
            let response = self.send(Request::get(url), Some(token)).await?;
            Ok(String::from_utf8_lossy(&response.body).into_owned())
        })
    }

    /// GitLab retries a pipeline's failed and cancelled jobs either way.
    fn rerun_ci_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
        _failed_only: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/pipelines/{id}/retry", self.project_url(full_name));
            self.send(Request::post(url, ""), Some(token)).await?;
            Ok(())
        })
    }

    fn can_start_runs(&self) -> bool {
        true
    }

    fn can_set_run_variables(&self) -> bool {
        true
    }

    fn can_play_jobs(&self) -> bool {
        true
    }

    /// Runs a manual job (`POST /projects/:id/jobs/:job_id/play`).
    fn play_ci_job<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        job: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let job: u64 = job.parse().map_err(|_| Error::NotFound)?;
            let url = format!("{}/jobs/{job}/play", self.project_url(full_name));
            self.send(Request::post(url, ""), Some(token)).await?;
            Ok(())
        })
    }

    fn workflows<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Workflow>>> {
        Box::pin(async {
            Ok(vec![Workflow {
                id: "pipeline".to_owned(),
                name: "Pipeline".to_owned(),
                path: ".gitlab-ci.yml".to_owned(),
            }])
        })
    }

    fn start_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        _workflow: &'a str,
        branch: &'a str,
        inputs: &'a RunInputs,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/pipeline", self.project_url(full_name));
            // `spec:inputs` are typed; variables are strings.
            let mut body = json!({ "ref": branch });
            if !inputs.inputs.is_empty() {
                body["inputs"] = serde_json::Value::Object(inputs.inputs_as_json());
            }
            if !inputs.variables.is_empty() {
                body["variables"] = serde_json::Value::Array(inputs.variables_as_list());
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
            let url = format!("{}/pipelines/{id}/cancel", self.project_url(full_name));
            self.send(Request::post(url, ""), Some(token)).await?;
            Ok(())
        })
    }

    /// Deployment approvals are GitLab Premium's; elsewhere no deployment
    /// is ever blocked, so none is listed.
    fn can_approve_deployments(&self) -> bool {
        true
    }

    /// The pipeline's deployments blocked on an approval
    /// (`GET /projects/:id/deployments?status=blocked`), newest first.
    /// GitLab doesn't say who may approve until someone tries.
    fn pending_approvals<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<PendingApproval>>> {
        Box::pin(async move {
            let url = format!(
                "{}/deployments?status=blocked&order_by=id&sort=desc&per_page=100",
                self.project_url(full_name)
            );
            // Every page: a busy project keeps more than a hundred blocked
            // deployments of older pipelines above this one's.
            let mut deployments: Vec<BlockedDeployment> = Vec::new();
            for response in self.pages(token, url).await? {
                deployments.extend(self.parse::<Vec<BlockedDeployment>>(&response.body)?);
            }
            Ok(deployments
                .into_iter()
                .filter(|d| {
                    d.deployable
                        .as_ref()
                        .and_then(|job| job.pipeline.as_ref())
                        .is_some_and(|pipeline| pipeline.id == run)
                })
                .map(|d| PendingApproval {
                    id: d.id.to_string(),
                    environment: d.environment.map_or_default(|e| e.name),
                    can_approve: None,
                    reviewers: Vec::new(),
                })
                .collect())
        })
    }

    /// `POST /projects/:id/deployments/:deployment_id/approval` for each.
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
            // Every id is checked before any is sent, so a bad one doesn't
            // leave some decided and some not.
            let ids = approvals
                .iter()
                .map(|a| a.id.parse::<u64>().map_err(|_| Error::NotFound))
                .collect::<Result<Vec<u64>>>()?;
            for id in ids {
                let url = format!("{}/deployments/{id}/approval", self.project_url(full_name));
                let mut body = json!({ "status": if approve { "approved" } else { "rejected" } });
                if !comment.trim().is_empty() {
                    body["comment"] = json!(comment.trim());
                }
                self.send(
                    Request::post(url, body.to_string()).header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            }
            Ok(())
        })
    }

    fn can_list_artifacts(&self) -> bool {
        true
    }

    /// Each job's artifacts archive, for the jobs that kept one. GitLab
    /// lists `artifacts_file` for as long as the archive can be downloaded.
    fn ci_artifacts<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiArtifact>>> {
        Box::pin(async move {
            let url = format!(
                "{}/pipelines/{run}/jobs?per_page=100",
                self.project_url(full_name)
            );
            let mut jobs = Vec::new();
            for page in self.pages(token, url).await? {
                jobs.extend(self.parse::<Vec<PipelineJob>>(&page.body)?);
            }
            Ok(jobs
                .into_iter()
                .filter_map(|job| {
                    let file = job.artifacts_file?;
                    let id = job.id?;
                    // The host's own extension, if it is plainly one.
                    let extension = file
                        .filename
                        .rsplit_once('.')
                        .map(|(_, extension)| extension)
                        .filter(|e| {
                            (1..=8).contains(&e.len())
                                && e.chars().all(|c| c.is_ascii_alphanumeric())
                        })
                        .unwrap_or("zip")
                        .to_owned();
                    Some(CiArtifact {
                        id: id.to_string(),
                        file_name: format!("{}-artifacts.{extension}", file_name(&job.name)),
                        name: job.name,
                        size: file.size,
                        expired: false,
                        expires_at: job.artifacts_expire_at,
                        download_url: None,
                    })
                })
                .collect())
        })
    }

    fn download_ci_artifact<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        artifact: &'a CiArtifact,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!(
                "{}/jobs/{}/artifacts",
                self.project_url(full_name),
                percent_encode(&artifact.id)
            );
            self.download(Request::get(url), token, dest).await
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
            // Members of the project and of the groups above it.
            let response = self
                .send(
                    Request::get(format!(
                        "{}/members/all?per_page=100",
                        self.project_url(full_name)
                    )),
                    Some(token),
                )
                .await?;
            let people: Vec<User> = self.parse(&response.body)?;
            Ok(people.into_iter().map(User::into_person).collect())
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
            if reviewers.iter().any(Reviewer::is_team) {
                return Err(no_team_reviews());
            }
            // Reviewers are set by id, all at once, so keep the ones
            // already asked.
            let (url, mut ids) = self.reviewer_ids(token, full_name, number).await?;
            for reviewer in reviewers {
                let username = reviewer.key();
                let id = self.user_id(token, username).await?;
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            self.set_reviewer_ids(token, url, &ids).await
        })
    }

    fn reviewer_states<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<ReviewerStatus>>>> {
        Box::pin(async move {
            let url = format!(
                "{}/merge_requests/{number}/reviewers",
                self.project_url(full_name)
            );
            // Anyone who can may approve without having been asked to
            // review, and GitLab lists those with the approvals only. A
            // host that won't say who approved (404, 403) still has the
            // reviewers; one that couldn't be reached hasn't said, and
            // the read fails rather than an approval going unshown.
            let approvals = format!(
                "{}/merge_requests/{number}/approvals",
                self.project_url(full_name)
            );
            let (response, approvals) = futures::join!(
                self.send(Request::get(url), Some(token)),
                self.send(Request::get(approvals), Some(token)),
            );
            let reviewers: Vec<MergeReviewer> = self.parse(&response?.body)?;
            let approved_by = match approvals {
                Ok(response) => self
                    .parse::<Approvers>(&response.body)
                    .map_or_default(|a| a.approved_by),
                Err(error) if error.is_no_answer() => return Err(error),
                Err(_) => Vec::new(),
            };
            let mut states: Vec<ReviewerStatus> = reviewers
                .into_iter()
                .map(MergeReviewer::into_status)
                .collect();
            for approver in approved_by {
                let person = approver.user.into_person();
                if states
                    .iter()
                    .any(|s| s.reviewer.is_person(&person.username))
                {
                    continue;
                }
                states.push(ReviewerStatus {
                    reviewer: Reviewer::Person(person.username),
                    display_name: person.display_name,
                    avatar_url: person.avatar_url,
                    state: ReviewState::Approved,
                    review_id: None,
                });
            }
            Ok(Some(states))
        })
    }

    fn can_remove_reviewers(&self) -> bool {
        true
    }

    /// Sets the reviewers to the ones there are, less `reviewer`.
    fn remove_reviewer<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let Reviewer::Person(username) = reviewer else {
                return Err(no_team_reviews());
            };
            // Their id comes from the merge request's own reviewers, so
            // it is the one asked who goes; someone no longer among them
            // leaves nothing to send, and the set isn't written back.
            let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            let response = self.send(Request::get(url.clone()), Some(token)).await?;
            let current: ReviewerIds = self.parse(&response.body)?;
            let named = |user: &UserId| {
                user.username
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(username))
            };
            if !current.reviewers.iter().any(named) {
                return Ok(());
            }
            let ids: Vec<u64> = current
                .reviewers
                .iter()
                .filter(|user| !named(user))
                .map(|user| user.id)
                .collect();
            self.set_reviewer_ids(token, url, &ids).await
        })
    }

    fn can_rerequest_reviews(&self) -> bool {
        true
    }

    /// Only GraphQL asks a reviewer again (`mergeRequestReviewerRereview`):
    /// REST has no such endpoint.
    fn rerequest_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let Reviewer::Person(username) = reviewer else {
                return Err(no_team_reviews());
            };
            let id = self.user_id(token, username).await?;
            let query = "mutation($project: ID!, $iid: String!, $user: UserID!) { \
                mergeRequestReviewerRereview(input: {projectPath: $project, iid: $iid, userId: $user}) { errors } }";
            let body = json!({
                "query": query,
                "variables": {
                    "project": full_name,
                    "iid": number.to_string(),
                    "user": format!("gid://gitlab/User/{id}"),
                },
            });
            let graphql = format!("{}/graphql", self.api.trim_end_matches("/v4"));
            let response = self
                .send(
                    Request::post(graphql, body.to_string())
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let answer: GraphqlAnswer = self.parse(&response.body)?;
            let errors: Vec<String> = answer
                .errors
                .into_iter()
                .map(|e| e.message)
                .chain(
                    answer
                        .data
                        .and_then(|d| d.merge_request_reviewer_rereview)
                        .map_or_default(|r| r.errors),
                )
                .collect();
            if errors.is_empty() {
                Ok(())
            } else {
                Err(Error::Rejected(errors.join(" ")))
            }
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
            let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            let request = match options {
                Some(options) => {
                    let mut body = merge_body(options);
                    // `auto_merge` since GitLab 17.11; older servers know
                    // only the name it replaced.
                    body["auto_merge"] = json!(true);
                    body["merge_when_pipeline_succeeds"] = json!(true);
                    Request::put(format!("{url}/merge"), body.to_string())
                        .header("Content-Type", "application/json")
                }
                None => Request::post(format!("{url}/cancel_merge_when_pipeline_succeeds"), ""),
            };
            self.send(request, Some(token)).await.map_err(head_moved)?;
            Ok(())
        })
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
        Box::pin(self.board_train(token, full_name, number, expected_head))
    }

    fn dequeue_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.leave_train(token, full_name, number))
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
            // GitLab rebases the source branch in the background.
            self.send(
                Request::put(
                    format!(
                        "{}/merge_requests/{number}/rebase",
                        self.project_url(full_name)
                    ),
                    "",
                ),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    /// The merge request's "Delete source branch when merge request is
    /// accepted" (`force_remove_source_branch`), which starts from the
    /// project's setting.
    fn deletes_branch_on_merge<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async move {
            let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            let response = self.send(Request::get(url), Some(token)).await?;
            let merge: serde_json::Value = self.parse(&response.body)?;
            // Unset (null) keeps the branch.
            Ok(Some(
                merge
                    .get("force_remove_source_branch")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            ))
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
            // GitLab marks drafts with a `Draft:` title.
            let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
            let response = self.send(Request::get(url.clone()), Some(token)).await?;
            let current: Titled = self.parse(&response.body)?;
            let title = draft_title(&current.title, draft, "Draft: ");
            self.send(
                Request::put(url, json!({ "title": title }).to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(Some(title))
        })
    }

    fn set_assignees<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        usernames: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut ids = Vec::new();
            for username in usernames {
                ids.push(self.user_id(token, username).await?);
            }
            let path = match kind {
                ItemKind::PullRequest => "merge_requests",
                ItemKind::Issue => "issues",
            };
            self.send(
                Request::put(
                    format!("{}/{path}/{number}", self.project_url(full_name)),
                    json!({ "assignee_ids": ids }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn can_edit_line_comments(&self) -> bool {
        true
    }

    // A line comment is one of the pull request's comments.
    fn edit_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        id: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        self.edit_comment(token, full_name, ItemKind::PullRequest, number, id, body)
    }

    fn delete_line_comment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        self.delete_comment(token, full_name, ItemKind::PullRequest, number, id)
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
            self.send(
                Request::put(
                    format!(
                        "{}/{}/{number}/notes/{id}",
                        self.project_url(full_name),
                        item_path(kind)
                    ),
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
        kind: ItemKind,
        number: u64,
        id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.send(
                Request::delete(format!(
                    "{}/{}/{number}/notes/{id}",
                    self.project_url(full_name),
                    item_path(kind)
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
            // To-dos can be filtered by a project's numeric id only, so they
            // are filtered by path here.
            Ok(self
                .pending_todos(token)
                .await?
                .into_iter()
                .filter(|todo| todo.repository.as_deref() == Some(full_name))
                .take(50)
                .collect())
        })
    }

    fn can_list_all_notifications(&self) -> bool {
        true
    }

    fn all_notifications<'a>(
        &'a self,
        token: &'a str,
        _last_modified: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll>> {
        Box::pin(async move {
            Ok(NotificationPoll {
                notifications: Some(self.pending_todos(token).await?),
                last_modified: None,
                poll_interval: None,
            })
        })
    }

    fn mark_all_notifications_read<'a>(
        &'a self,
        token: &'a str,
        _read_before: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/todos/mark_as_done", self.api);
            self.send(Request::post(url, Vec::new()), Some(token))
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
            let url = format!("{}/todos/{}/mark_as_done", self.api, percent_encode(id));
            self.send(Request::post(url, Vec::new()), Some(token))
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
                    Request::post(format!("{}/fork", self.project_url(full_name)), "{}")
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(self.parse::<Project>(&response.body)?.into_remote())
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
                        "{}/milestones?state=active&per_page=100",
                        self.project_url(full_name)
                    )),
                    Some(token),
                )
                .await?;
            let bodies: Vec<MilestoneBody> = self.parse(&response.body)?;
            let mut milestones: Vec<Milestone> = bodies
                .into_iter()
                .map(MilestoneBody::into_milestone)
                .collect();
            crate::types::sort_milestones(&mut milestones);
            Ok(milestones)
        })
    }

    fn set_milestone<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        kind: ItemKind,
        number: u64,
        id: Option<u64>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // 0 takes it out of its milestone.
            self.send(
                Request::put(
                    format!(
                        "{}/{}/{number}",
                        self.project_url(full_name),
                        item_path(kind)
                    ),
                    json!({ "milestone_id": id.unwrap_or(0) }).to_string(),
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
                    Request::get(format!(
                        "{}/labels?per_page=100",
                        self.project_url(full_name)
                    )),
                    Some(token),
                )
                .await?;
            let labels: Vec<LabelBody> = self.parse(&response.body)?;
            Ok(labels
                .into_iter()
                .map(|l| Label {
                    name: l.name,
                    color: l
                        .color
                        .map(|c| c.trim_start_matches('#').to_owned())
                        .filter(|c| c.len() == 6),
                })
                .collect())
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
                        format!("{}/labels", self.project_url(full_name)),
                        json!({ "name": name, "color": format!("#{color}") }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let label: LabelBody = self.parse(&response.body)?;
            Ok(Label {
                name: label.name,
                color: label
                    .color
                    .map(|c| c.trim_start_matches('#').to_owned())
                    .filter(|c| c.len() == 6),
            })
        })
    }

    fn pull_request_ref(&self, number: u64) -> Option<String> {
        Some(format!("merge-requests/{number}/head"))
    }
}

impl<C: HttpClient> GitLab<C> {
    /// A release from its body, with a link to its page when GitLab sends
    /// none.
    fn release(&self, full_name: &str, release: ReleaseBody) -> Release {
        let web_url = release
            .links
            .and_then(|links| links.this)
            .unwrap_or_else(|| {
                format!(
                    "https://{}/{full_name}/-/releases/{}",
                    self.host,
                    percent_encode(&release.tag_name)
                )
            });
        Release {
            id: None,
            name: release
                .name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| release.tag_name.clone()),
            tag: release.tag_name,
            web_url,
            body: release.description.unwrap_or_default(),
            draft: false,
            prerelease: release.upcoming_release,
            published_at: release.released_at.or(release.created_at),
            author: release.author.map(|author| author.username),
            assets: release
                .assets
                .map_or_default(|assets| assets.links)
                .into_iter()
                .map(|link| ReleaseAsset {
                    name: link.name,
                    url: link.url,
                    size: None,
                    downloads: None,
                })
                .collect(),
            upload_url: None,
        }
    }

    /// The diff a line comment's position names, by its three commits, from
    /// the merge request at `mr_url`.
    async fn diff_refs(&self, token: &str, mr_url: &str) -> Result<DiffRefs> {
        let response = self.send(Request::get(mr_url), Some(token)).await?;
        Ok(self.parse::<DiffRefsBody>(&response.body)?.diff_refs)
    }

    /// The emoji reactions on note `id` of a merge request or issue.
    async fn awards(
        &self,
        token: &str,
        full_name: &str,
        kind: ItemKind,
        number: u64,
        id: &str,
    ) -> Result<Vec<Award>> {
        let url = award_url(&self.project_url(full_name), kind, number, id);
        let response = self
            .send(Request::get(format!("{url}?per_page=100")), Some(token))
            .await?;
        self.parse(&response.body)
    }

    /// Approves merge request `number`, and leaves `body` as a comment.
    async fn approve(&self, token: &str, full_name: &str, number: u64, body: &str) -> Result<()> {
        self.send(
            Request::post(
                format!(
                    "{}/merge_requests/{number}/approve",
                    self.project_url(full_name)
                ),
                "{}",
            )
            .header("Content-Type", "application/json"),
            Some(token),
        )
        .await?;
        if !body.trim().is_empty() {
            self.add_comment(token, full_name, ItemKind::PullRequest, number, body)
                .await?;
        }
        Ok(())
    }

    /// The version this GitLab runs, such as `19.2.1-ee`.
    async fn version(&self, token: &str) -> Result<String> {
        let response = self
            .send(Request::get(format!("{}/version", self.api)), Some(token))
            .await?;
        Ok(self.parse::<VersionBody>(&response.body)?.version)
    }

    /// Fails unless a GitLab at `version` can request changes through the
    /// API: an older one would publish the review and quietly drop the
    /// request.
    fn check_request_changes(&self, version: &str) -> Result<()> {
        if gitlab_version(version).is_some_and(|v| v >= REQUEST_CHANGES_SINCE) {
            return Ok(());
        }
        let (major, minor) = REQUEST_CHANGES_SINCE;
        Err(Error::Rejected(format!(
            "Requesting changes needs GitLab {major}.{minor} or later, and {} runs {version}. Leave a comment instead.",
            self.host
        )))
    }

    /// Whether publishing a review on the merge request at `mr_url` would
    /// also send draft notes this account left pending there, such as in
    /// the browser: a GitLab at `version` too old to publish only some
    /// publishes them all.
    async fn publishes_other_drafts(
        &self,
        token: &str,
        mr_url: &str,
        version: &str,
    ) -> Result<bool> {
        if gitlab_version(version).is_some_and(|v| v >= PUBLISH_SOME_SINCE) {
            return Ok(false);
        }
        let pending = self
            .send(
                Request::get(format!("{mr_url}/draft_notes?per_page=1")),
                Some(token),
            )
            .await;
        match pending {
            Ok(response) => Ok(!self.parse::<Vec<DraftNote>>(&response.body)?.is_empty()),
            // A GitLab too old for draft notes has none pending.
            Err(Error::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Takes back the draft notes `ids` of a review that failed: left
    /// behind, they would go out with the next one.
    async fn discard_drafts(&self, token: &str, mr_url: &str, ids: &[u64]) {
        for id in ids {
            let _ = self
                .send(
                    Request::delete(format!("{mr_url}/draft_notes/{id}")),
                    Some(token),
                )
                .await;
        }
    }

    /// Publishes this account's draft notes `ids` on merge request `number`
    /// as one review. With a `summary`, it also requests changes and leaves
    /// the summary as the review's note.
    async fn publish_drafts(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        ids: &[u64],
        summary: Option<&str>,
    ) -> Result<()> {
        // `ids` is honored from GitLab 19.7; an older one publishes every
        // pending draft note of this account, so the caller has checked
        // that there are no others.
        let mut body = json!({ "ids": ids });
        if let Some(summary) = summary {
            body["reviewer_state"] = json!("requested_changes");
            if !summary.trim().is_empty() {
                body["note"] = json!(summary);
            }
        }
        self.send(
            Request::post(
                format!(
                    "{}/merge_requests/{number}/draft_notes/bulk_publish",
                    self.project_url(full_name)
                ),
                body.to_string(),
            )
            .header("Content-Type", "application/json"),
            Some(token),
        )
        .await?;
        Ok(())
    }

    /// A review as separate comments, for a GitLab without draft notes.
    async fn review_one_by_one(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        verdict: Option<Verdict>,
        body: &str,
        comments: &[DraftComment],
    ) -> Result<()> {
        for (sent, comment) in comments.iter().enumerate() {
            self.add_line_comment(token, full_name, number, "", &comment.target, &comment.body)
                .await
                .map_err(|error| Error::after_sending(sent, error))?;
        }
        match verdict {
            Some(verdict) => self.review(token, full_name, number, verdict, body).await,
            None if body.trim().is_empty() => Ok(()),
            None => self
                .add_comment(token, full_name, ItemKind::PullRequest, number, body)
                .await
                .map(|_| ()),
        }
        .map_err(|error| Error::after_sending(comments.len(), error))
    }

    /// Merge request `number`'s URL, and the ids of its reviewers.
    async fn reviewer_ids(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<(String, Vec<u64>)> {
        let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
        let response = self.send(Request::get(url.clone()), Some(token)).await?;
        let current: ReviewerIds = self.parse(&response.body)?;
        Ok((url, current.reviewers.iter().map(|user| user.id).collect()))
    }

    /// Sets the reviewers of the merge request at `url` to exactly `ids`.
    async fn set_reviewer_ids(&self, token: &str, url: String, ids: &[u64]) -> Result<()> {
        self.send(
            Request::put(url, json!({ "reviewer_ids": ids }).to_string())
                .header("Content-Type", "application/json"),
            Some(token),
        )
        .await?;
        Ok(())
    }

    /// The id of the user named `username`.
    async fn user_id(&self, token: &str, username: &str) -> Result<u64> {
        let response = self
            .send(
                Request::get(format!(
                    "{}/users?username={}",
                    self.api,
                    percent_encode(username)
                )),
                Some(token),
            )
            .await?;
        let found: Vec<UserId> = self.parse(&response.body)?;
        found
            .first()
            .map(|user| user.id)
            .ok_or_else(|| Error::Rejected(format!("There's no GitLab user named {username}.")))
    }

    /// The API's address for an upload's web page at `path` on this host:
    /// its secret and file name, under this project or the project with
    /// the id it names. Nothing else: the id is a number and the secret
    /// letters and digits, so the address can't name another part of the
    /// API.
    fn upload_api_url(&self, full_name: &str, path: &str) -> Option<String> {
        let path = path.strip_prefix('/')?;
        let (project, rest) = if let Some(rest) = path.strip_prefix("-/project/") {
            let (id, rest) = rest.split_once('/')?;
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (id.to_owned(), rest)
        } else {
            let own = format!("{full_name}/");
            let rest = path.strip_prefix(&own).or_else(|| {
                // The project's path in any case, as GitLab takes it.
                let head = path.get(..own.len())?;
                head.eq_ignore_ascii_case(&own).then(|| &path[own.len()..])
            })?;
            (percent_encode(full_name), rest)
        };
        let rest = rest.strip_prefix("-/").unwrap_or(rest);
        let (secret, name) = rest.strip_prefix("uploads/")?.split_once('/')?;
        if secret.is_empty()
            || !secret.bytes().all(|b| b.is_ascii_alphanumeric())
            || name.is_empty()
            || name.contains('/')
        {
            return None;
        }
        Some(format!(
            "{}/projects/{project}/uploads/{secret}/{name}",
            self.api
        ))
    }

    fn project_url(&self, full_name: &str) -> String {
        format!("{}/projects/{}", self.api, percent_encode(full_name))
    }

    fn page_url(&self, first: String, cursor: Option<&String>) -> Result<String> {
        match cursor {
            Some(cursor) if cursor.starts_with(&format!("{}/", self.api)) => Ok(cursor.clone()),
            Some(_) => Err(Error::Rejected(
                "That page link is not from GitLab.".to_owned(),
            )),
            None => Ok(first),
        }
    }
}

impl User {
    fn into_person(self) -> Person {
        Person {
            username: self.username,
            display_name: self.name.filter(|n| !n.is_empty()),
            avatar_url: self.avatar_url,
        }
    }
}

fn labels(names: Vec<String>) -> Vec<Label> {
    names
        .into_iter()
        .map(|name| Label { name, color: None })
        .collect()
}

/// The list parameters for a search from the list's filter: words in the
/// title or description, the author, every label, and the milestone.
fn search_params(query: &ItemQuery, merge_requests: bool) -> String {
    let Some(search) = &query.search else {
        return String::new();
    };
    let mut out = String::new();
    if !search.text.is_empty() {
        let _ = write!(out, "&search={}", percent_encode(&search.text));
        // The project issue list has no `in`, and searches both anyway.
        if merge_requests {
            out.push_str("&in=title%2Cdescription");
        }
    }
    if let Some(author) = &search.author {
        let _ = write!(out, "&author_username={}", percent_encode(author));
    }
    if !search.labels.is_empty() {
        let _ = write!(out, "&labels={}", percent_encode(&search.labels.join(",")));
    }
    if let Some(milestone) = &search.milestone {
        let _ = write!(out, "&milestone={}", percent_encode(milestone));
    }
    out
}

/// What `POST /projects/:id/uploads` answers.
#[derive(Deserialize)]
struct UploadBody {
    markdown: String,
}

#[derive(Deserialize)]
struct ReleaseLinks {
    #[serde(rename = "self")]
    this: Option<String>,
}

#[derive(Deserialize)]
struct ReleaseBody {
    tag_name: String,
    name: Option<String>,
    #[serde(rename = "_links")]
    links: Option<ReleaseLinks>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    released_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    upcoming_release: bool,
    #[serde(default)]
    author: Option<PipelineUser>,
    #[serde(default)]
    assets: Option<ReleaseAssets>,
}

#[derive(Deserialize)]
struct ReleaseAssets {
    #[serde(default)]
    links: Vec<ReleaseLink>,
}

#[derive(Deserialize)]
struct ReleaseLink {
    name: String,
    url: String,
}

#[derive(Deserialize)]
struct Note {
    #[serde(default)]
    id: u64,
    body: String,
    author: Option<User>,
    #[serde(default)]
    system: bool,
    created_at: String,
    position: Option<NotePosition>,
}

impl Note {
    fn into_comment(self) -> Comment {
        Comment {
            id: crate::types::comment_id(self.id),
            author: self.author.map_or_default(User::into_person),
            body: self.body,
            created_at: self.created_at,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct DiffRefsBody {
    diff_refs: DiffRefs,
}

#[derive(Deserialize)]
#[allow(clippy::struct_field_names)] // GitLab's names.
struct DiffRefs {
    base_sha: String,
    start_sha: String,
    head_sha: String,
}

#[derive(Deserialize)]
struct Discussion {
    id: String,
    notes: Vec<PositionedNote>,
}

#[derive(Deserialize)]
struct PositionedNote {
    #[serde(default)]
    id: u64,
    body: String,
    author: Option<User>,
    #[serde(default)]
    system: bool,
    created_at: String,
    position: Option<NotePosition>,
    #[serde(default)]
    resolved: bool,
}

#[derive(Deserialize)]
struct NotePosition {
    old_path: Option<String>,
    new_path: Option<String>,
    old_line: Option<u32>,
    new_line: Option<u32>,
    /// The lines a comment on several lines covers.
    #[serde(default)]
    line_range: Option<LineRange>,
}

#[derive(Deserialize)]
struct LineRange {
    start: Option<RangeLine>,
}

#[derive(Deserialize)]
struct RangeLine {
    old_line: Option<u32>,
    new_line: Option<u32>,
}

#[derive(Deserialize)]
struct MergeRequestCommit {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    author_name: String,
    #[serde(default)]
    authored_date: String,
    web_url: Option<String>,
}

#[derive(Deserialize)]
struct MergeRequestDiff {
    old_path: String,
    new_path: String,
    #[serde(default)]
    new_file: bool,
    #[serde(default)]
    renamed_file: bool,
    #[serde(default)]
    deleted_file: bool,
    #[serde(default)]
    diff: String,
}

#[derive(Deserialize)]
struct Pipeline {
    id: u64,
    status: String,
    #[serde(default)]
    iid: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "ref")]
    git_ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    user: Option<PipelineUser>,
}

#[derive(Deserialize)]
struct PipelineUser {
    username: String,
}

#[derive(Deserialize)]
struct PipelineJob {
    #[serde(default)]
    id: Option<u64>,
    name: String,
    status: String,
    web_url: Option<String>,
    /// Present while the job's artifacts archive can be downloaded.
    #[serde(default)]
    artifacts_file: Option<ArtifactsFile>,
    #[serde(default)]
    artifacts_expire_at: Option<String>,
}

#[derive(Deserialize)]
struct ArtifactsFile {
    filename: String,
    #[serde(default)]
    size: Option<u64>,
}

/// A job name as a file name: path separators and spaces become `-`.
fn file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches(['-', '.']);
    if name.is_empty() {
        "job".to_owned()
    } else {
        name.to_owned()
    }
}

/// A deployment waiting on an approval, and the pipeline it is in.
#[derive(Deserialize)]
struct BlockedDeployment {
    id: u64,
    environment: Option<DeploymentEnvironment>,
    deployable: Option<DeploymentJob>,
}

#[derive(Deserialize)]
struct DeploymentEnvironment {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct DeploymentJob {
    pipeline: Option<DeploymentPipeline>,
}

#[derive(Deserialize)]
struct DeploymentPipeline {
    id: u64,
}

/// How far a pipeline, job or commit status has got.
fn status_state(status: &str) -> CheckState {
    match status {
        "success" => CheckState::Success,
        "failed" => CheckState::Failure,
        "canceled" | "skipped" => CheckState::Skipped,
        "manual" => CheckState::Manual,
        _ => CheckState::Pending,
    }
}

#[derive(Deserialize)]
struct CommitStatus {
    #[serde(default)]
    id: Option<u64>,
    name: String,
    status: String,
    target_url: Option<String>,
    #[serde(default)]
    pipeline_id: Option<u64>,
}

impl CommitStatus {
    /// The pipeline job this status is, by id, when it is one: a job has
    /// no link of its own, or one to its own page. A status another
    /// service posted links elsewhere, and is no job whose log can be
    /// read.
    fn job(&self) -> Option<String> {
        let id = self.id?;
        self.pipeline_id?;
        let own = match self.target_url.as_deref().filter(|url| !url.is_empty()) {
            None => true,
            Some(url) => {
                let path = url.split(['?', '#']).next().unwrap_or(url);
                path.ends_with(&format!("/jobs/{id}")) || path.ends_with(&format!("/builds/{id}"))
            }
        };
        own.then(|| id.to_string())
    }
}

#[derive(Deserialize)]
struct LabelBody {
    name: String,
    color: Option<String>,
}

#[derive(Deserialize)]
struct MilestoneBody {
    id: u64,
    title: String,
    due_date: Option<String>,
}

impl MilestoneBody {
    fn into_milestone(self) -> Milestone {
        Milestone {
            id: self.id,
            title: self.title,
            due_on: self.due_date,
        }
    }
}

fn item_path(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::PullRequest => "merge_requests",
        ItemKind::Issue => "issues",
    }
}

/// Where note `id`'s emoji reactions are listed and left.
fn award_url(project: &str, kind: ItemKind, number: u64, id: &str) -> String {
    format!(
        "{project}/{}/{number}/notes/{}/award_emoji",
        item_path(kind),
        percent_encode(id)
    )
}

/// The emoji GitLab names a [`crate::REACTIONS`] reaction by.
fn award_name(content: &str) -> Option<&'static str> {
    Some(match content {
        "+1" => "thumbsup",
        "-1" => "thumbsdown",
        "laugh" => "smile",
        "hooray" => "tada",
        "confused" => "confused",
        "heart" => "heart",
        "rocket" => "rocket",
        "eyes" => "eyes",
        _ => return None,
    })
}

/// The [`crate::REACTIONS`] reaction a GitLab emoji is, if it is one.
fn reaction_of(name: &str) -> Option<&'static str> {
    Some(match name {
        "thumbsup" => "+1",
        "thumbsdown" => "-1",
        "smile" | "laughing" => "laugh",
        "tada" => "hooray",
        "confused" => "confused",
        "heart" => "heart",
        "rocket" => "rocket",
        "eyes" => "eyes",
        _ => return None,
    })
}

/// A line comment's position: the file and line in the diff `refs` name.
fn position(refs: &DiffRefs, target: &LineTarget) -> Value {
    let mut position = json!({
        "position_type": "text",
        "base_sha": refs.base_sha,
        "start_sha": refs.start_sha,
        "head_sha": refs.head_sha,
        "new_path": target.path,
        "old_path": target.old_path.as_ref().unwrap_or(&target.path),
    });
    if let Some(line) = target.new_line {
        position["new_line"] = json!(line);
    }
    if let Some(line) = target.old_line {
        position["old_line"] = json!(line);
    }
    if let Some(start) = target.start {
        let end = (target.old_line, target.new_line, start.end_position);
        let start = (start.old_line, start.new_line, start.start_position);
        position["line_range"] = json!({
            "start": range_end(&target.path, start),
            "end": range_end(&target.path, end),
        });
    }
    position
}

/// A range's first line as a [`LineComment`] has it, `(start_line,
/// old_start_line)`, from its `(old, new)` numbers. An unchanged first
/// line is on both sides: it takes the old one when the comment's last
/// line is a removed one (`ends_old`), so the range reads as one side's.
fn range_start(
    start: Option<(Option<u32>, Option<u32>)>,
    ends_old: bool,
) -> (Option<u32>, Option<u32>) {
    match start {
        Some((Some(old), _)) if ends_old => (None, Some(old)),
        Some((_, Some(new))) => (Some(new), None),
        Some((old, None)) => (None, old),
        None => (None, None),
    }
}

/// One end of a comment's range of lines: its line code, which names the
/// file and where the line sits on both sides, whether it was added or
/// removed, and its line numbers.
fn range_end(
    path: &str,
    (old, new, (old_at, new_at)): (Option<u32>, Option<u32>, (u32, u32)),
) -> Value {
    let mut end = json!({ "line_code": line_code(path, old_at, new_at) });
    match (old, new) {
        (None, Some(_)) => end["type"] = json!("new"),
        (Some(_), None) => end["type"] = json!("old"),
        // Unchanged lines have no type.
        _ => {}
    }
    // GitLab refuses a `null` line number, so the missing side is left out.
    if let Some(line) = old {
        end["old_line"] = json!(line);
    }
    if let Some(line) = new {
        end["new_line"] = json!(line);
    }
    end
}

/// GitLab's name for a line of a file's diff: `<SHA-1 of the path>_<old>_<new>`.
fn line_code(path: &str, old: u32, new: u32) -> String {
    format!("{}_{old}_{new}", sha1_smol::Sha1::from(path).digest())
}

/// Why a request for changes isn't sent while other draft notes are
/// pending on an older GitLab.
fn other_drafts() -> Error {
    let (major, minor) = PUBLISH_SOME_SINCE;
    Error::Rejected(format!(
        "You have pending review comments on this merge request, and GitLab before {major}.{minor} would publish them with the request for changes. Submit or discard them on GitLab first."
    ))
}

/// `(major, minor)` from a GitLab version such as `19.2.1-ee`.
fn gitlab_version(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split(['.', '-']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// `text` as a generic package's name, version or file name may spell it:
/// letters, digits and `.`, `_`, `-`, `+`, with anything else as `-`,
/// and no `..`.
fn package_part(text: &str) -> String {
    let mut part: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+') {
                c
            } else {
                '-'
            }
        })
        .collect();
    // A version can't hold `..`.
    while part.contains("..") {
        part = part.replace("..", ".");
    }
    // A part of only dots would be read as a step in the path.
    if part.chars().all(|c| c == '.') {
        "-".to_owned()
    } else {
        part
    }
}

#[derive(Deserialize)]
struct Award {
    id: u64,
    name: String,
    user: Option<User>,
}

#[derive(Deserialize)]
struct DraftNote {
    id: u64,
}

#[derive(Deserialize)]
struct VersionBody {
    version: String,
}

#[derive(Deserialize)]
struct MergeRequest {
    iid: u64,
    title: String,
    description: Option<String>,
    author: Option<User>,
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    merge_when_pipeline_succeeds: bool,
    source_branch: String,
    target_branch: String,
    sha: Option<String>,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    reviewers: Vec<User>,
    #[serde(default)]
    assignees: Vec<User>,
    milestone: Option<MilestoneBody>,
    user_notes_count: Option<u32>,
    created_at: String,
    updated_at: String,
    web_url: String,
    references: Option<References>,
}

#[derive(Deserialize)]
struct References {
    full: String,
}

impl MergeRequest {
    fn into_pull_request(self) -> PullRequest {
        let state = match self.state.as_str() {
            "merged" => ItemState::Merged,
            "closed" | "locked" => ItemState::Closed,
            _ if self.draft || self.work_in_progress => ItemState::Draft,
            _ => ItemState::Open,
        };
        PullRequest {
            number: self.iid,
            title: self.title,
            body: self.description.unwrap_or_default(),
            author: self.author.map_or_default(User::into_person),
            state,
            head: self.source_branch,
            head_sha: self.sha,
            head_fork: match (self.source_project_id, self.target_project_id) {
                (Some(source), Some(target)) if source != target => {
                    Some(format!("project {source}"))
                }
                // A source project that is gone: still a fork, whose
                // branch isn't this project's branch of the same name.
                (None, Some(_)) => Some(crate::types::UNKNOWN_FORK.to_owned()),
                _ => None,
            },
            base: self.target_branch,
            auto_merge: self.merge_when_pipeline_succeeds,
            labels: labels(self.labels),
            reviewers: self
                .reviewers
                .into_iter()
                .map(|r| Reviewer::Person(r.username))
                .collect(),
            assignees: self.assignees.into_iter().map(|a| a.username).collect(),
            milestone: self.milestone.map(MilestoneBody::into_milestone),
            comments: self.user_notes_count,
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.web_url,
        }
    }
}

#[derive(Deserialize)]
struct IssueBody {
    iid: u64,
    title: String,
    description: Option<String>,
    author: Option<User>,
    state: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    assignees: Vec<User>,
    milestone: Option<MilestoneBody>,
    user_notes_count: Option<u32>,
    created_at: String,
    updated_at: String,
    web_url: String,
}

impl IssueBody {
    fn into_issue(self) -> Issue {
        Issue {
            number: self.iid,
            title: self.title,
            body: self.description.unwrap_or_default(),
            author: self.author.map_or_default(User::into_person),
            state: if self.state == "closed" {
                ItemState::Closed
            } else {
                ItemState::Open
            },
            labels: labels(self.labels),
            assignees: self.assignees.into_iter().map(|a| a.username).collect(),
            milestone: self.milestone.map(MilestoneBody::into_milestone),
            comments: self.user_notes_count,
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.web_url,
            not_planned: false,
            kinds: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct Titled {
    title: String,
}

#[derive(Deserialize)]
struct UserId {
    id: u64,
    username: Option<String>,
}

/// GitLab asks people, not groups, to review.
fn no_team_reviews() -> Error {
    Error::Rejected("GitLab can't ask a group to review.".to_owned())
}

/// One entry of `GET /projects/:id/merge_requests/:iid/reviewers`.
#[derive(Deserialize)]
struct MergeReviewer {
    user: User,
    #[serde(default)]
    state: String,
}

/// Who approved a merge request, from `GET
/// /projects/:id/merge_requests/:iid/approvals`.
#[derive(Deserialize)]
struct Approvers {
    #[serde(default)]
    approved_by: Vec<Approver>,
}

#[derive(Deserialize)]
struct Approver {
    user: User,
}

impl MergeReviewer {
    fn into_status(self) -> ReviewerStatus {
        let state = match self.state.as_str() {
            "approved" => ReviewState::Approved,
            "requested_changes" => ReviewState::ChangesRequested,
            // Reviewed without a verdict, or took an approval back.
            "reviewed" | "unapproved" => ReviewState::Commented,
            // `unreviewed`, `review_started`.
            _ => ReviewState::Requested,
        };
        let person = self.user.into_person();
        ReviewerStatus {
            reviewer: Reviewer::Person(person.username),
            display_name: person.display_name,
            avatar_url: person.avatar_url,
            state,
            review_id: None,
        }
    }
}

#[derive(Deserialize)]
struct GraphqlAnswer {
    data: Option<RereviewData>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RereviewData {
    merge_request_reviewer_rereview: Option<MutationErrors>,
}

#[derive(Deserialize)]
struct MutationErrors {
    #[serde(default)]
    errors: Vec<String>,
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
}

#[derive(Deserialize)]
struct ReviewerIds {
    #[serde(default)]
    reviewers: Vec<UserId>,
}

#[derive(Deserialize)]
struct User {
    username: String,
    name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct Namespace {
    id: u64,
}

#[derive(Deserialize)]
struct ProjectNamespace {
    full_path: String,
}

#[derive(Deserialize)]
struct ProjectId {
    id: u64,
}

#[derive(Deserialize)]
struct Project {
    path: String,
    path_with_namespace: String,
    namespace: ProjectNamespace,
    description: Option<String>,
    visibility: Option<String>,
    #[serde(rename = "forked_from_project")]
    forked_from: Option<Value>,
    #[serde(default)]
    archived: bool,
    default_branch: Option<String>,
    http_url_to_repo: String,
    ssh_url_to_repo: Option<String>,
    web_url: String,
    last_activity_at: Option<String>,
    star_count: Option<u64>,
}

impl Project {
    fn into_remote(self) -> RemoteRepository {
        RemoteRepository {
            full_name: self.path_with_namespace,
            owner: self.namespace.full_path,
            name: self.path,
            description: self.description.filter(|d| !d.is_empty()),
            // Internal projects are visible to every signed-in user of the
            // instance, not the public: treat them as private.
            private: self.visibility.as_deref() != Some("public"),
            fork: self.forked_from.is_some_and(|f| !f.is_null()),
            archived: self.archived,
            default_branch: self.default_branch,
            clone_https: self.http_url_to_repo,
            clone_ssh: self.ssh_url_to_repo,
            web_url: self.web_url,
            updated_at: self.last_activity_at,
            stars: self.star_count,
            // GitLab lists languages per project only, one request each.
            language: None,
        }
    }
}
#[derive(Deserialize)]
struct TodoBody {
    id: u64,
    project: Option<TodoProject>,
    action_name: String,
    target_type: String,
    target: Option<TodoTarget>,
    target_url: Option<String>,
    #[serde(default)]
    body: String,
    updated_at: String,
}

#[derive(Deserialize)]
struct TodoProject {
    path_with_namespace: String,
}

#[derive(Deserialize, Default)]
struct TodoTarget {
    iid: Option<u64>,
    title: Option<String>,
}

#[derive(Deserialize)]
struct EventUser {
    username: String,
}

/// One entry of `resource_label_events`.
#[derive(Deserialize)]
struct LabelEvent {
    action: String,
    user: Option<EventUser>,
    created_at: String,
    label: Option<EventLabel>,
}

#[derive(Deserialize)]
struct EventLabel {
    name: String,
}

/// One entry of `resource_milestone_events`.
#[derive(Deserialize)]
struct MilestoneEvent {
    action: String,
    user: Option<EventUser>,
    created_at: String,
    milestone: Option<EventMilestone>,
}

#[derive(Deserialize)]
struct EventMilestone {
    title: String,
}

/// One entry of `resource_state_events`.
#[derive(Deserialize)]
struct StateEvent {
    state: String,
    user: Option<EventUser>,
    created_at: String,
}

/// `GET /personal_access_tokens/self`.
#[derive(Deserialize)]
struct AccessTokenBody {
    #[serde(default)]
    scopes: Vec<String>,
    /// `YYYY-MM-DD`, or none for a token that doesn't expire.
    expires_at: Option<String>,
}

/// `GET /oauth/token/info`.
#[derive(Deserialize)]
struct OAuthInfoBody {
    #[serde(default)]
    scope: Vec<String>,
    /// Seconds left, or none.
    expires_in: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::{gitlab_version, package_part};

    #[test]
    fn package_parts_cant_step_through_the_path() {
        assert_eq!(package_part("v1.2.0"), "v1.2.0");
        assert_eq!(package_part("../../etc/passwd"), ".-.-etc-passwd");
        assert_eq!(package_part("Bonsai 1.2%2F.dmg"), "Bonsai-1.2-2F.dmg");
        assert_eq!(package_part(".."), "-");
        assert_eq!(package_part("."), "-");
        assert_eq!(package_part(""), "-");
    }

    #[test]
    fn gitlab_versions_compare_by_number() {
        assert_eq!(gitlab_version("19.2.0-ee"), Some((19, 2)));
        assert_eq!(gitlab_version("19.10.1"), Some((19, 10)));
        assert!(gitlab_version("19.10.1") > gitlab_version("19.7.0-pre"));
        assert_eq!(gitlab_version("unknown"), None);
    }
}
