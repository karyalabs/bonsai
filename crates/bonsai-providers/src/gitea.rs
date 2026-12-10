//! Gitea and Forgejo, such as Codeberg or a self-hosted server: REST
//! `/api/v1` with a personal access token.

use futures::stream::{self, StreamExt as _};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Account, AssetUpload, AttachTo, BoxFuture, Capabilities, ChangedFile, ChangedFiles, Check,
    CheckState, CiArtifact, CiRun, Comment, DraftComment, Error, EventKind, FileBody, FileChange,
    HttpClient, InvolvedPull, Involvement, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, KeyUse,
    Label, LineComment, LineTarget, MergeMethod, MergeOptions, Milestone, NewIssue, NewPullRequest,
    NewRelease, NewRepository, Notification, NotificationPoll, NotificationSubject, Page, Person,
    Provider, ProviderKind, PullCommit, PullCommits, PullRequest, Release, ReleaseAsset,
    ReleaseEdit, RemoteRepository, RepositoryQuery, RepositoryScope, Request, Response, Result,
    ReviewState, Reviewer, ReviewerStatus, RunInputs, StateFilter, TimelineEvent, Verdict,
    Workflow, attachment_markdown, count_lines, draft_title,
    github::next_link,
    path_on_host, percent_encode,
    types::{image_bytes, image_request},
};

mod readiness;
mod search;

const PER_PAGE: u32 = 50;
/// The most pages of one long list that are read.
const MAX_PAGES: usize = 10;
/// The most reviews whose line comments are read, one request each.
const MAX_COMMENTED_REVIEWS: usize = 50;
/// How many comments' reactions are read at once.
const REACTIONS_AT_ONCE: usize = 8;

pub struct Gitea<C> {
    client: C,
    /// Such as `codeberg.org` or `git.example.com`.
    host: String,
    api: String,
}

impl<C: HttpClient> Gitea<C> {
    /// A Gitea or Forgejo server, such as `codeberg.org`.
    pub fn new(client: C, host: &str) -> Self {
        let host = host.trim_end_matches('/').to_ascii_lowercase();
        Self {
            client,
            api: format!("https://{host}/api/v1"),
            host,
        }
    }

    async fn send(&self, request: Request, token: Option<&str>) -> Result<Response> {
        let mut request = request
            .header("Accept", "application/json")
            .header("User-Agent", "Bonsai");
        if let Some(token) = token {
            request = request.header("Authorization", format!("token {token}"));
        }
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

    fn error(&self, response: &Response) -> Error {
        let message = serde_json::from_slice::<ErrorBody>(&response.body)
            .ok()
            .and_then(|body| body.message)
            .filter(|message| !message.is_empty());
        match response.status {
            401 => Error::Unauthorized(self.host.clone()),
            404 => Error::NotFound,
            429 => Error::RateLimited(
                self.host.clone(),
                crate::http::retry_at(response, None, crate::token::now()),
            ),
            403 if message.as_deref().and_then(required_scopes).is_some() => Error::MissingScope {
                host: self.host.clone(),
                scopes: message
                    .as_deref()
                    .and_then(required_scopes)
                    .unwrap_or_default(),
            },
            403 | 405 | 409 | 422 => match message {
                Some(message) => Error::Rejected(message),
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
            Some(_) => Err(Error::Rejected(format!(
                "That page link is not from {}.",
                self.host
            ))),
            None => Ok(first),
        }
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
            // Gitea answers `null` for an empty list.
            items.extend(
                self.parse::<Option<Vec<T>>>(&page.body)?
                    .unwrap_or_default(),
            );
        }
        Ok((items, more))
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, token: &str, url: String) -> Result<T> {
        let response = self.send(Request::get(url), Some(token)).await?;
        self.parse(&response.body)
    }

    async fn send_json(
        &self,
        request: fn(String, Vec<u8>) -> Request,
        token: &str,
        url: String,
        body: &serde_json::Value,
    ) -> Result<Response> {
        self.send(
            request(url, body.to_string().into_bytes()).header("Content-Type", "application/json"),
            Some(token),
        )
        .await
    }

    /// Where the reactions on comment `id` are listed, left and taken back.
    fn reactions_url(&self, full_name: &str, id: &str) -> Result<String> {
        Ok(format!(
            "{}/issues/comments/{}/reactions",
            self.repo_url(full_name)?,
            percent_encode(id)
        ))
    }

    /// The reactions on comment `id`, all of them.
    async fn reactions(&self, token: &str, full_name: &str, id: &str) -> Result<Vec<ReactionBody>> {
        // Gitea answers `null` for a comment without reactions.
        let reactions: Option<Vec<ReactionBody>> =
            self.get(token, self.reactions_url(full_name, id)?).await?;
        Ok(reactions.unwrap_or_default())
    }

    async fn user(&self, token: &str) -> Result<User> {
        self.get(token, format!("{}/user", self.api)).await
    }

    async fn list(
        &self,
        token: &str,
        scope: &RepositoryScope,
        query: &RepositoryQuery,
    ) -> Result<Page<RemoteRepository>> {
        let search = query.search.trim();
        let first = if query.cursor.is_some() {
            String::new()
        } else {
            match scope {
                RepositoryScope::Mine if search.is_empty() => {
                    format!("{}/user/repos?limit={PER_PAGE}", self.api)
                }
                // Repositories the account owns or can write to, by name.
                RepositoryScope::Mine => {
                    let user = self.user(token).await?;
                    self.search_url(search, &format!("&uid={}", user.id))
                }
                RepositoryScope::Starred if search.is_empty() => {
                    format!("{}/user/starred?limit={PER_PAGE}", self.api)
                }
                RepositoryScope::Starred => {
                    let user = self.user(token).await?;
                    self.search_url(search, &format!("&starredBy={}", user.id))
                }
                RepositoryScope::Everywhere if search.is_empty() => {
                    return Ok(Page {
                        items: Vec::new(),
                        next: None,
                    });
                }
                // Every repository the account can see, descriptions too.
                RepositoryScope::Everywhere => self.search_url(search, "&includeDesc=true"),
                RepositoryScope::Organization(org) if search.is_empty() => format!(
                    "{}/orgs/{}/repos?limit={PER_PAGE}",
                    self.api,
                    percent_encode(org)
                ),
                RepositoryScope::Organization(org) => {
                    let org: Organization = self
                        .get(token, format!("{}/orgs/{}", self.api, percent_encode(org)))
                        .await?;
                    self.search_url(search, &format!("&uid={}&exclusive=true", org.id))
                }
            }
        };
        let url = self.page_url(first, query.cursor.as_ref())?;
        let is_search = url.starts_with(&format!("{}/repos/search", self.api));
        let response = self.send(Request::get(url), Some(token)).await?;
        let items: Vec<Repo> = if is_search {
            self.parse::<SearchResults>(&response.body)?.data
        } else {
            self.parse(&response.body)?
        };
        Ok(Page {
            items: items.into_iter().map(Repo::into_remote).collect(),
            next: response.header("link").and_then(next_link),
        })
    }

    /// `/repos/search` for `q` with `filter`, most recently updated first.
    fn search_url(&self, q: &str, filter: &str) -> String {
        format!(
            "{}/repos/search?q={}{filter}&sort=updated&order=desc&limit={PER_PAGE}",
            self.api,
            percent_encode(q),
        )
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
            "{}/pulls?state={}&sort=recentupdate&limit={PER_PAGE}",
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
            "{}/issues?state={}&type=issues&limit={PER_PAGE}",
            self.repo_url(full_name)?,
            state_param(query.state)
        );
        let url = self.page_url(first, query.cursor.as_ref())?;
        let response = self.send(Request::get(url), Some(token)).await?;
        let issues: Vec<IssueBody> = self.parse(&response.body)?;
        Ok(Page {
            items: issues
                .into_iter()
                .filter(|issue| issue.pull_request.is_none())
                .map(IssueBody::into_issue)
                .collect(),
            next: response.header("link").and_then(next_link),
        })
    }

    async fn label_ids(&self, token: &str, full_name: &str, names: &[String]) -> Result<Vec<u64>> {
        let labels: Vec<LabelBody> = self
            .get(
                token,
                format!("{}/labels?limit=100", self.repo_url(full_name)?),
            )
            .await?;
        Ok(names
            .iter()
            .filter_map(|name| labels.iter().find(|l| &l.name == name).map(|l| l.id))
            .collect())
    }

    /// The review comments of a pull request's reviews: of the newest
    /// [`MAX_COMMENTED_REVIEWS`] that have any, when there are more.
    async fn review_comments(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Vec<ReviewComment>> {
        let reviews: Vec<Review> = self
            .newest_pages(
                token,
                format!(
                    "{}/pulls/{number}/reviews?limit={PER_PAGE}",
                    self.repo_url(full_name)?
                ),
            )
            .await?;
        let commented: Vec<&Review> = reviews.iter().filter(|r| r.comments_count > 0).collect();
        let newest = &commented[commented.len().saturating_sub(MAX_COMMENTED_REVIEWS)..];
        let mut comments = Vec::new();
        for review in newest {
            let mut more: Vec<ReviewComment> = self
                .get(
                    token,
                    format!(
                        "{}/pulls/{number}/reviews/{}/comments",
                        self.repo_url(full_name)?,
                        review.id
                    ),
                )
                .await?;
            comments.append(&mut more);
        }
        comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(comments)
    }
}

/// What the merge endpoint is sent. The title and message go by the names
/// both Gitea and Forgejo read (`MergeTitleField`, `MergeMessageField`).
fn merge_body(options: &MergeOptions) -> serde_json::Value {
    let how = match options.method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
    };
    let mut body = json!({ "Do": how });
    if options.writes_commit() {
        if let Some(title) = options.title.as_deref().filter(|t| !t.trim().is_empty()) {
            body["MergeTitleField"] = json!(title.trim());
        }
        if let Some(message) = &options.message {
            body["MergeMessageField"] = json!(message.trim());
        }
    }
    // Left out, the repository's own default
    // (`default_delete_branch_after_merge`) decides.
    if let Some(delete) = options.delete_branch {
        body["delete_branch_after_merge"] = json!(delete);
    }
    if let Some(sha) = &options.expected_head {
        body["head_commit_id"] = json!(sha);
    }
    body
}

/// Gitea's 409 for a `head_commit_id` that is no longer the head.
fn head_moved(error: Error) -> Error {
    match error {
        Error::Rejected(message) if message.contains("head out of date") => Error::HeadMoved,
        other => other,
    }
}

fn state_param(state: StateFilter) -> &'static str {
    match state {
        StateFilter::Open => "open",
        StateFilter::Closed => "closed",
        StateFilter::All => "all",
    }
}

/// Splits a unified diff of many files into each file's hunks, by the path
/// after `b/` on its `diff --git` line.
fn split_diff(diff: &str) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = Vec::new();
    for chunk in diff.split("diff --git ").skip(1) {
        let Some((header, rest)) = chunk.split_once('\n') else {
            continue;
        };
        let Some(path) = header.rsplit_once(" b/").map(|(_, path)| path.trim()) else {
            continue;
        };
        let hunks = rest
            .find("@@")
            .map_or_default(|start| rest[start..].trim_end().to_owned());
        files.push((path.to_owned(), hunks));
    }
    files
}

impl<C: HttpClient> Provider for Gitea<C> {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gitea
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
            let user = self.user(token).await?;
            Ok(Account {
                kind: ProviderKind::Gitea,
                host: self.host.clone(),
                api_url: self.api.clone(),
                username: user.login,
                display_name: user.full_name.filter(|n| !n.is_empty()),
                avatar_url: user.avatar_url,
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
            let orgs: Vec<Organization> = self
                .get(token, format!("{}/user/orgs?limit={PER_PAGE}", self.api))
                .await?;
            Ok(orgs
                .into_iter()
                .filter_map(Organization::into_path)
                .collect())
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
            let repo: Repo = self.get(token, self.repo_url(full_name)?).await?;
            Ok(repo.into_remote())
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
                "description": new.description.clone().unwrap_or_default(),
                "private": new.private,
                "auto_init": false,
            });
            let response = self.send_json(Request::post, token, url, &body).await?;
            Ok(self.parse::<Repo>(&response.body)?.into_remote())
        })
    }

    fn git_username(&self, account: &Account) -> String {
        account.username.clone()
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
        Box::pin(async move {
            // Gitea marks a pull request as a draft by its title.
            let title = if new.draft {
                format!("WIP: {}", new.title)
            } else {
                new.title.clone()
            };
            let body = json!({
                "title": title,
                "body": new.body,
                "head": new.qualified_head(),
                "base": new.base,
            });
            let response = self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/pulls", self.repo_url(full_name)?),
                    &body,
                )
                .await?;
            Ok(self
                .parse::<Pull>(&response.body)?
                .into_pull_request(full_name))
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
            let listed = self.newest_pages::<CommentBody>(
                token,
                format!(
                    "{}/issues/{number}/comments?limit=100",
                    self.repo_url(full_name)?
                ),
            );
            // What a reviewer wrote as they approved, asked for changes or
            // commented is kept with the review: the comments list leaves
            // it out.
            let (comments, messages) = if kind == ItemKind::PullRequest {
                let (comments, reviews) = futures::join!(
                    listed,
                    // As the reviewers' row asks, so both are one request.
                    self.newest_pages::<ReviewMessage>(
                        token,
                        format!(
                            "{}/pulls/{number}/reviews?limit=50",
                            self.repo_url(full_name)?
                        ),
                    ),
                );
                (comments?, reviews?)
            } else {
                (listed.await?, Vec::new())
            };
            // Comments don't carry their reactions; each one's are read on
            // its own, and a comment whose reactions can't be read shows
            // none.
            let mut comments: Vec<Comment> =
                stream::iter(comments.into_iter().map(CommentBody::into_comment))
                    .map(|mut comment| async move {
                        if !comment.id.is_empty()
                            && let Ok(reactions) =
                                self.reactions(token, full_name, &comment.id).await
                        {
                            comment.reactions = crate::types::count_reactions(
                                reactions.iter().map(|r| r.content.as_str()),
                            );
                        }
                        comment
                    })
                    .buffered(REACTIONS_AT_ONCE)
                    .collect()
                    .await;
            if !messages.is_empty() {
                comments.extend(messages.into_iter().filter_map(ReviewMessage::into_comment));
                // Both are oldest first.
                comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            }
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
        Box::pin(async move {
            self.send_json(
                Request::post,
                token,
                format!("{}/pulls/{number}/merge", self.repo_url(full_name)?),
                &merge_body(options),
            )
            .await
            .map_err(head_moved)?;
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
            let response = self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/issues", self.repo_url(full_name)?),
                    &json!({ "title": new.title, "body": new.body }),
                )
                .await?;
            Ok(self.parse::<IssueBody>(&response.body)?.into_issue())
        })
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
                .send_json(
                    Request::post,
                    token,
                    format!("{}/releases", self.repo_url(full_name)?),
                    &body,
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
            let url = format!("{}/releases?limit=30", self.repo_url(full_name)?);
            let releases: Vec<ReleaseBody> = self.get(token, url).await?;
            Ok(releases.into_iter().map(Release::from).collect())
        })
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
        // Gitea verifies SSH signatures with the account's keys.
        _usage: KeyUse,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let body = json!({ "title": title, "key": key });
            self.send_json(
                Request::post,
                token,
                format!("{}/user/keys", self.api),
                &body,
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
                Involvement::ReviewRequested => "review_requested=true",
                Involvement::Authored => "created=true",
            };
            let url = format!(
                "{}/repos/issues/search?type=pulls&state=open&{who}&limit={PER_PAGE}",
                self.api
            );
            let found: Vec<SearchedIssue> = self.get(token, url).await?;
            Ok(found
                .into_iter()
                .map(SearchedIssue::into_involved)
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
                .send_json(
                    Request::patch,
                    token,
                    format!("{}/releases/{id}", self.repo_url(full_name)?),
                    &body,
                )
                .await?;
            let release: ReleaseBody = self.parse(&response.body)?;
            Ok(release.into())
        })
    }

    // An attachment belongs to an issue or pull request (`POST
    // /repos/{owner}/{repo}/issues/{index}/assets`), so one being written
    // has nowhere to put a file yet.
    fn can_upload_attachments(&self, to: AttachTo) -> bool {
        matches!(to, AttachTo::Item(..))
    }

    // `[attachment] MAX_SIZE`'s default since Gitea 1.21 (4 MB before);
    // a server that takes less says so.
    fn attachment_limit(&self) -> Option<u64> {
        Some(2048 * 1024 * 1024)
    }

    fn upload_attachment<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        to: AttachTo,
        file: AssetUpload,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let AttachTo::Item(_, number) = to else {
                return Err(Error::Rejected(
                    "Gitea attaches files once the pull request or issue exists.".to_owned(),
                ));
            };
            let url = format!(
                "{}/issues/{number}/assets?name={}",
                self.repo_url(full_name)?,
                percent_encode(&file.name)
            );
            let body = FileBody::Multipart {
                field: "attachment".to_owned(),
                file_name: file.name.clone(),
                content_type: file.content_type,
                path: file.path,
            };
            let response = self
                .send(Request::post(url, Vec::new()).file(body), Some(token))
                .await?;
            let asset: ReleaseAssetBody = self.parse(&response.body)?;
            let name = if asset.name.is_empty() {
                file.name
            } else {
                asset.name
            };
            Ok(attachment_markdown(&name, &asset.browser_download_url))
        })
    }

    // Attachments live at `/attachments/<uuid>` on the host (or under the
    // repository, `/owner/repo/attachments/<uuid>`), and are read with the
    // token. Anything else on the host is read as anyone can, without it:
    // the address is whatever a comment's author wrote.
    fn fetch_image<'a>(
        &'a self,
        token: &'a str,
        _full_name: &'a str,
        url: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let Some(path) = path_on_host(url, &self.host) else {
                return Err(Error::NotFound);
            };
            let attachment = path.rsplit_once("/attachments/").is_some_and(|(_, id)| {
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
            let response = self
                .send(image_request(url), attachment.then_some(token))
                .await?;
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
            let id = release.id.ok_or_else(|| {
                Error::Rejected("This release has no id to attach files to.".into())
            })?;
            let url = format!(
                "{}/releases/{id}/assets?name={}",
                self.repo_url(full_name)?,
                percent_encode(&file.name)
            );
            let body = FileBody::Multipart {
                field: "attachment".to_owned(),
                file_name: file.name,
                content_type: file.content_type,
                path: file.path,
            };
            let response = self
                .send(Request::post(url, Vec::new()).file(body), Some(token))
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
                Verdict::Approve => "APPROVED",
                Verdict::RequestChanges => "REQUEST_CHANGES",
            };
            self.send_json(
                Request::post,
                token,
                format!("{}/pulls/{number}/reviews", self.repo_url(full_name)?),
                &json!({ "event": event, "body": body }),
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
                Some(Verdict::Approve) => "APPROVED",
                Some(Verdict::RequestChanges) => "REQUEST_CHANGES",
                None => "COMMENT",
            };
            let comments: Vec<serde_json::Value> = comments
                .iter()
                .map(|comment| {
                    let target = &comment.target;
                    json!({
                        "path": target.path,
                        "body": comment.body,
                        "new_position": target.new_line.unwrap_or(0),
                        "old_position": if target.new_line.is_some() { 0 } else { target.old_line.unwrap_or(0) },
                    })
                })
                .collect();
            self.send_json(
                Request::post,
                token,
                format!("{}/pulls/{number}/reviews", self.repo_url(full_name)?),
                &json!({
                    "event": event,
                    "body": body,
                    "commit_id": head_sha,
                    "comments": comments,
                }),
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
            let comments = self.review_comments(token, full_name, number).await?;
            Ok(conversations(comments))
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
            if target.new_line.is_none() && target.old_line.is_none() {
                return Err(Error::Rejected("Pick a line to comment on.".into()));
            }
            // A line comment is a review with one comment in it.
            let review = json!({
                "event": "COMMENT",
                "body": "",
                "commit_id": head_sha,
                "comments": [{
                    "path": target.path,
                    "body": body,
                    "new_position": target.new_line.unwrap_or(0),
                    "old_position": if target.new_line.is_some() { 0 } else { target.old_line.unwrap_or(0) },
                }],
            });
            let response = self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/pulls/{number}/reviews", self.repo_url(full_name)?),
                    &review,
                )
                .await?;
            let review: Review = self.parse(&response.body)?;
            let comments: Vec<ReviewComment> = self
                .get(
                    token,
                    format!(
                        "{}/pulls/{number}/reviews/{}/comments",
                        self.repo_url(full_name)?,
                        review.id
                    ),
                )
                .await?;
            comments
                .into_iter()
                .last()
                .map(ReviewComment::into_line_comment)
                .ok_or(Error::NotFound)
        })
    }

    fn reply_to_thread<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _thread: &'a str,
        _body: &'a str,
    ) -> BoxFuture<'a, Result<Comment>> {
        Box::pin(async move {
            Err(Error::Rejected(
                "Gitea doesn't take replies to line comments from apps. Reply on the website."
                    .into(),
            ))
        })
    }

    /// Gitea and Forgejo take replies to a line comment on the website
    /// only.
    fn can_reply_to_threads(&self) -> bool {
        false
    }

    /// Gitea and Forgejo resolve conversations on the website only.
    fn can_resolve_threads(&self) -> bool {
        false
    }

    fn set_thread_resolved<'a>(
        &'a self,
        _token: &'a str,
        _full_name: &'a str,
        _number: u64,
        _thread: &'a str,
        _resolved: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            Err(Error::Rejected(
                "Gitea doesn't let apps resolve conversations. Resolve it on the website.".into(),
            ))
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
                "{}/pulls/{number}/files?limit=100",
                self.repo_url(full_name)?
            );
            // A page holds as many as the server allows, 50 unless it
            // is set up otherwise, whatever is asked for: every page is
            // read, up to the most files that are.
            let mut files: Vec<PullFile> = Vec::new();
            let mut url = Some(first.clone());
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
                // Nor is one that answers what an earlier page did: a
                // server that takes no notice of the page asked for.
                if !read.answers(&response.body) {
                    cut = true;
                    break;
                }
                // Gitea answers `null` for an empty list.
                let listed = self
                    .parse::<Option<Vec<PullFile>>>(&response.body)?
                    .unwrap_or_default();
                pages += 1;
                // The next page is the `Link` header's, on this
                // account's API only, so the token never goes to another
                // host; or the one after this when that names another
                // address than the one signed in to, or the server says
                // only that there is one.
                let has_more = response
                    .header("x-hasmore")
                    .is_some_and(|more| more.eq_ignore_ascii_case("true"));
                url = match response.header("link").and_then(next_link) {
                    Some(next) if next.starts_with(&format!("{}/", self.api)) => Some(next),
                    Some(_) => Some(crate::http::numbered_page(&first, pages + 1)),
                    None => has_more.then(|| crate::http::numbered_page(&first, pages + 1)),
                }
                .filter(|_| !listed.is_empty());
                files.extend(listed);
                if files.len() >= crate::MOST_CHANGED_FILES {
                    break;
                }
            }
            let more =
                cut || unread.is_some() || url.is_some() || files.len() > crate::MOST_CHANGED_FILES;
            files.truncate(crate::MOST_CHANGED_FILES);
            // The files list has no hunks; the pull request's diff does.
            // A diff that wasn't answered (the network, a rate limit, a
            // sign-in refused, a gateway or a server that's down for now)
            // fails the read: without it the files would show with no
            // lines, as if that were the answer. Any other refusal, such
            // as a 500 from a diff too large for Gitea to make, is its
            // answer: the files show without their lines.
            let mut lines_unread = None;
            let diff = match self
                .send(
                    Request::get(format!("{}/pulls/{number}.diff", self.repo_url(full_name)?)),
                    Some(token),
                )
                .await
            {
                Ok(response) => String::from_utf8_lossy(&response.body).into_owned(),
                Err(
                    error @ (Error::Network { .. }
                    | Error::RateLimited(..)
                    | Error::Unauthorized(_)
                    | Error::Status {
                        status: 502..=504, ..
                    }),
                ) => {
                    // A list already cut short by a page that wasn't
                    // answered shows what was read of it, and says why
                    // its files have no lines.
                    lines_unread = Some(crate::http::later_page_unread(error, unread.is_some())?);
                    String::new()
                }
                Err(_) => String::new(),
            };
            let hunks = split_diff(&diff);
            let files = files
                .into_iter()
                .map(|file| {
                    let patch = hunks
                        .iter()
                        .find(|(path, _)| *path == file.filename)
                        .map(|(_, hunks)| hunks.clone())
                        .filter(|hunks| !hunks.is_empty());
                    let (additions, deletions) = match (&patch, file.additions, file.deletions) {
                        (Some(patch), 0, 0) => count_lines(patch),
                        (_, a, d) => (a, d),
                    };
                    ChangedFile {
                        change: match file.status.as_str() {
                            "added" => FileChange::Added,
                            "deleted" | "removed" => FileChange::Removed,
                            "renamed" => FileChange::Renamed,
                            _ => FileChange::Modified,
                        },
                        path: file.filename,
                        old_path: file.previous_filename.filter(|p| !p.is_empty()),
                        additions,
                        deletions,
                        patch,
                    }
                })
                .collect();
            Ok(ChangedFiles {
                files,
                more,
                unread,
                lines_unread,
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
                "{}/issues/{number}/timeline?limit={PER_PAGE}",
                self.repo_url(full_name)?
            );
            let entries: Vec<TimelineEntry> = self.newest_pages(token, url).await?;
            Ok(entries
                .into_iter()
                .filter_map(TimelineEntry::into_event)
                .collect())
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
            // Gitea and Forgejo find only the pull request merged as this
            // commit: its merge commit, or the commit a squash made.
            let url = format!(
                "{}/commits/{}/pull",
                self.repo_url(full_name)?,
                percent_encode(sha)
            );
            match self.send(Request::get(url), Some(token)).await {
                Ok(response) => Ok(vec![
                    self.parse::<Pull>(&response.body)?
                        .into_pull_request(full_name),
                ]),
                Err(Error::NotFound) => Ok(Vec::new()),
                Err(error) => Err(error),
            }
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
                "{}/pulls/{number}/commits?limit={PER_PAGE}",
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

    fn checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Check>>> {
        Box::pin(async move { Ok(self.checks_and_runs(token, full_name, sha).await?.0) })
    }

    fn can_rerun_checks(&self) -> bool {
        true
    }

    /// The commit's failed Actions runs, their failed jobs run again,
    /// where the server can ([`Provider::rerun_ci_run`]).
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

    /// The failed runs on the head commit that are the pull request's:
    /// made for it (a `pull_request` event on its ref), or for the
    /// branch it comes from when that is in this repository. A run of
    /// a tag or of another branch at the same commit, or a scheduled
    /// one, isn't the pull request's to start.
    fn rerun_failed_pull_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(async move {
            let (checks, runs) = self.checks_and_runs(token, full_name, sha).await?;
            let failed = crate::types::failed_runs(&checks);
            let whose = " of this pull request";
            if failed.is_empty() {
                return Err(crate::types::no_failed_runs(self, whose));
            }
            let pull: PullHead = self
                .get(
                    token,
                    format!("{}/pulls/{number}", self.repo_url(full_name)?),
                )
                .await?;
            // The branch it comes from, when that is this repository's:
            // a fork's branch runs nothing here by its name.
            let own = pull
                .head
                .repo
                .as_ref()
                .is_none_or(|repo| repo.full_name.eq_ignore_ascii_case(full_name));
            let source = own.then_some(pull.head.name.as_str());
            let again: Vec<u64> = failed
                .into_iter()
                .filter(|id| {
                    runs.iter()
                        .find(|run| run.id == *id)
                        .is_some_and(|run| run_is_of_pull(run, number, source))
                })
                .collect();
            if again.is_empty() {
                return Err(crate::types::no_failed_runs(self, whose));
            }
            crate::types::rerun_runs(self, token, full_name, &again).await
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
        Box::pin(async move {
            let response = self
                .send_json(
                    Request::post,
                    token,
                    format!("{}/issues/{number}/comments", self.repo_url(full_name)?),
                    &json!({ "body": body }),
                )
                .await?;
            Ok(self.parse::<CommentBody>(&response.body)?.into_comment())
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
            let path = match kind {
                ItemKind::PullRequest => "pulls",
                ItemKind::Issue => "issues",
            };
            self.send_json(
                Request::patch,
                token,
                format!("{}/{path}/{number}", self.repo_url(full_name)?),
                &json!({ "state": if open { "open" } else { "closed" } }),
            )
            .await?;
            Ok(())
        })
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
            let mut fields = serde_json::Map::new();
            if let Some(title) = &edit.title {
                fields.insert("title".to_owned(), json!(title));
            }
            if let Some(text) = &edit.body {
                fields.insert("body".to_owned(), json!(text));
            }
            if !fields.is_empty() {
                self.send_json(
                    Request::patch,
                    token,
                    format!("{}/issues/{number}", self.repo_url(full_name)?),
                    &serde_json::Value::Object(fields),
                )
                .await?;
            }
            // The base is the pull request's own field.
            if let Some(base) = &edit.base {
                self.send_json(
                    Request::patch,
                    token,
                    format!("{}/pulls/{number}", self.repo_url(full_name)?),
                    &json!({ "base": base }),
                )
                .await?;
            }
            if let Some(labels) = &edit.labels {
                // Labels are set by id.
                let ids = self.label_ids(token, full_name, labels).await?;
                self.send_json(
                    Request::put,
                    token,
                    format!("{}/issues/{number}/labels", self.repo_url(full_name)?),
                    &json!({ "labels": ids }),
                )
                .await?;
            }
            Ok(())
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
            let people: Vec<User> = self
                .get(token, format!("{}/assignees", self.repo_url(full_name)?))
                .await?;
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
            self.send_json(
                Request::post,
                token,
                format!(
                    "{}/pulls/{number}/requested_reviewers",
                    self.repo_url(full_name)?
                ),
                &reviewers_body(reviewers),
            )
            .await?;
            Ok(())
        })
    }

    fn can_request_team_reviews(&self) -> bool {
        true
    }

    /// The organization teams with access to the repository; a
    /// repository a user owns has none.
    fn reviewer_teams<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Reviewer>>> {
        Box::pin(async move {
            let teams: Option<Vec<TeamBody>> = match self
                .get(token, format!("{}/teams", self.repo_url(full_name)?))
                .await
            {
                Ok(teams) => teams,
                Err(Error::NotFound) => None,
                Err(error) => return Err(error),
            };
            Ok(teams
                .unwrap_or_default()
                .into_iter()
                .map(|team| Reviewer::team(team.name))
                .collect())
        })
    }

    /// Each person's or team's latest review: Gitea keeps a review request
    /// as a review too (`REQUEST_REVIEW`).
    fn reviewer_states<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<ReviewerStatus>>>> {
        Box::pin(async move {
            let reviews: Vec<ReviewBody> = self
                .newest_pages(
                    token,
                    format!(
                        "{}/pulls/{number}/reviews?limit=50",
                        self.repo_url(full_name)?
                    ),
                )
                .await?;
            Ok(Some(crate::types::fold_reviews(
                reviews.into_iter().filter_map(ReviewBody::into_entry),
            )))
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
            self.send_json(
                Request::delete_with,
                token,
                format!(
                    "{}/pulls/{number}/requested_reviewers",
                    self.repo_url(full_name)?
                ),
                &reviewers_body(std::slice::from_ref(reviewer)),
            )
            .await?;
            Ok(())
        })
    }

    fn can_rerequest_reviews(&self) -> bool {
        true
    }

    /// Asking again is the same request: Gitea adds a new request for
    /// anyone whose latest review isn't one.
    fn rerequest_review<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        self.request_reviewers(token, full_name, number, std::slice::from_ref(reviewer))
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
            self.send_json(
                Request::post,
                token,
                format!(
                    "{}/pulls/{number}/reviews/{}/dismissals",
                    self.repo_url(full_name)?,
                    percent_encode(review_id)
                ),
                &json!({ "message": message }),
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
            let url = format!("{}/pulls/{number}/merge", self.repo_url(full_name)?);
            match options {
                Some(options) => {
                    let mut body = merge_body(options);
                    body["merge_when_checks_succeed"] = json!(true);
                    self.send_json(Request::post, token, url, &body)
                        .await
                        .map_err(head_moved)?;
                }
                None => {
                    self.send(Request::delete(url), Some(token)).await?;
                }
            }
            Ok(())
        })
    }

    /// The repository's "Delete pull request branch after merge by
    /// default" (`default_delete_branch_after_merge`).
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
                .get("default_delete_branch_after_merge")
                .and_then(serde_json::Value::as_bool))
        })
    }

    fn branch_setting_is_repository_wide(&self) -> bool {
        true
    }

    fn merge_readiness<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<crate::MergeReadiness>>> {
        Box::pin(self.readiness(token, full_name, number))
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
                Request::post(
                    format!("{}/pulls/{number}/update", self.repo_url(full_name)?),
                    "",
                ),
                Some(token),
            )
            .await?;
            Ok(())
        })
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
            // Gitea and Forgejo mark drafts with a `WIP:` title.
            let url = format!("{}/pulls/{number}", self.repo_url(full_name)?);
            let current: Titled = self.get(token, url.clone()).await?;
            let title = draft_title(&current.title, draft, "WIP: ");
            self.send_json(Request::patch, token, url, &json!({ "title": title }))
                .await?;
            Ok(Some(title))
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
            self.send_json(
                Request::patch,
                token,
                format!("{}/issues/{number}", self.repo_url(full_name)?),
                &json!({ "assignees": usernames }),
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
            let mine = self.reactions(token, full_name, id).await?.iter().any(|r| {
                r.content == content
                    && r.user
                        .as_ref()
                        .is_some_and(|u| u.login.eq_ignore_ascii_case(me))
            });
            let url = self.reactions_url(full_name, id)?;
            let body = json!({ "content": content });
            if mine {
                // Gitea names the reaction to take back in the body.
                let mut request = Request::delete(url);
                request.body = body.to_string().into_bytes();
                self.send(
                    request.header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
                return Ok(false);
            }
            self.send_json(Request::post, token, url, &body).await?;
            Ok(true)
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
            self.send_json(
                Request::patch,
                token,
                format!("{}/issues/comments/{id}", self.repo_url(full_name)?),
                &json!({ "body": body }),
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
            let url = format!(
                "{}/notifications?status-types=unread&limit=50",
                self.repo_url(full_name)?
            );
            let threads: Vec<ThreadBody> = self.get(token, url).await?;
            Ok(threads
                .into_iter()
                .map(|thread| thread_notification(thread, Some(full_name)))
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
            let url = format!("{}/notifications?status-types=unread&limit=50", self.api);
            let threads: Vec<ThreadBody> = self.get(token, url).await?;
            Ok(NotificationPoll {
                notifications: Some(
                    threads
                        .into_iter()
                        .map(|thread| thread_notification(thread, None))
                        .collect(),
                ),
                last_modified: None,
                poll_interval: None,
            })
        })
    }

    fn mark_all_notifications_read<'a>(
        &'a self,
        token: &'a str,
        read_before: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut url = format!(
                "{}/notifications?status-types=unread&to-status=read",
                self.api
            );
            if let Some(at) = read_before {
                url.push_str("&last_read_at=");
                url.push_str(&percent_encode(at));
            }
            self.send(Request::put(url, Vec::new()), Some(token))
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
            let url = format!(
                "{}/notifications/threads/{}?to-status=read",
                self.api,
                percent_encode(id)
            );
            self.send(Request::patch(url, Vec::new()), Some(token))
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
                .send_json(
                    Request::post,
                    token,
                    format!("{}/forks", self.repo_url(full_name)?),
                    &json!({}),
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
            let bodies: Vec<MilestoneBody> = self
                .get(
                    token,
                    format!(
                        "{}/milestones?state=open&limit={PER_PAGE}",
                        self.repo_url(full_name)?
                    ),
                )
                .await?;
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
        _: ItemKind,
        number: u64,
        id: Option<u64>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // The issues endpoint sets a pull request's milestone too, and 0
            // takes it out of its milestone.
            self.send_json(
                Request::patch,
                token,
                format!("{}/issues/{number}", self.repo_url(full_name)?),
                &json!({ "milestone": id.unwrap_or(0) }),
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
            let labels: Vec<LabelBody> = self
                .get(
                    token,
                    format!("{}/labels?limit=100", self.repo_url(full_name)?),
                )
                .await?;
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
                .send_json(
                    Request::post,
                    token,
                    format!("{}/labels", self.repo_url(full_name)?),
                    &json!({ "name": name, "color": format!("#{color}") }),
                )
                .await?;
            let label: LabelBody = self.parse(&response.body)?;
            Ok(label.into_label())
        })
    }

    fn can_list_runs(&self) -> bool {
        true
    }

    /// Gitea 1.25 and Forgejo 12 list runs; older servers only list the
    /// jobs they ran (tasks), which are put back together into runs.
    fn ci_runs<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<CiRun>>> {
        Box::pin(async move {
            let repo = self.repo_url(full_name)?;
            let mut url = format!("{repo}/actions/runs?limit=30");
            if let Some(branch) = branch {
                // Gitea filters by `branch`, Forgejo by `ref`; each ignores
                // the other's.
                url = format!(
                    "{url}&branch={}&ref={}",
                    percent_encode(branch),
                    percent_encode(&format!("refs/heads/{branch}"))
                );
            }
            let runs = match self.get::<ActionRuns>(token, url).await {
                Ok(list) => list
                    .workflow_runs
                    .into_iter()
                    .map(ActionRun::into_run)
                    .collect::<Vec<_>>(),
                Err(Error::NotFound) => self.runs_from_tasks(token, &repo).await?,
                Err(error) => return Err(error),
            };
            // Forgejo before 15 lists every branch whatever is asked.
            Ok(runs
                .into_iter()
                .filter(|run| branch.is_none_or(|branch| run.branch == branch))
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
            let repo = self.repo_url(full_name)?;
            match self.run_jobs(token, &repo, id).await {
                Ok(jobs) => Ok(jobs.into_iter().map(ActionJob::into_check).collect()),
                // No job list before Gitea 1.25 and Forgejo 16: the run's
                // tasks stand in, found by its number.
                Err(Error::NotFound) => {
                    let number = match self
                        .get::<ActionRun>(token, format!("{repo}/actions/runs/{id}"))
                        .await
                    {
                        Ok(run) => run.number().unwrap_or(id),
                        // The run came from the tasks, numbered as such.
                        Err(Error::NotFound) => id,
                        Err(error) => return Err(error),
                    };
                    let tasks = self.tasks(token, &repo).await?;
                    Ok(tasks
                        .into_iter()
                        .filter(|task| task.run_number == number)
                        .map(|task| Check {
                            run: None,
                            state: action_state(&task.status, None),
                            name: task.name,
                            url: task.url.filter(|url| !url.is_empty()),
                            // A task's id is not its job's, so its log can't
                            // be read.
                            job: None,
                        })
                        .collect())
                }
                Err(error) => Err(error),
            }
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
            let url = format!(
                "{}/actions/jobs/{}/logs",
                self.repo_url(full_name)?,
                percent_encode(job)
            );
            match self.send(Request::get(url), Some(token)).await {
                Ok(response) => Ok(String::from_utf8_lossy(&response.body).into_owned()),
                // Forgejo answers 404 for a job no runner has picked up.
                Err(Error::NotFound) => Err(Error::Rejected(
                    "This job has no log yet, or the server can't send it.".into(),
                )),
                Err(error) => Err(error),
            }
        })
    }

    /// Gitea runs the failed jobs again itself; Forgejo runs each failed job
    /// again, with the jobs that need it.
    fn rerun_ci_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
        failed_only: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let repo = self.repo_url(full_name)?;
            let action = if failed_only {
                "rerun-failed-jobs"
            } else {
                "rerun"
            };
            let url = format!("{repo}/actions/runs/{id}/{action}");
            match self.send(Request::post(url, ""), Some(token)).await {
                Ok(_) => Ok(()),
                Err(Error::NotFound) if failed_only => {
                    self.rerun_failed_jobs(token, &repo, id).await
                }
                Err(Error::NotFound) => Err(no_api("run CI again")),
                Err(error) => Err(error),
            }
        })
    }

    fn can_list_artifacts(&self) -> bool {
        true
    }

    /// Gitea 1.24 and Forgejo 16 list a run's artifacts, like GitHub; they
    /// list only the ones `actions/upload-artifact@v4` and later made,
    /// which are the ones they can download.
    fn ci_artifacts<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        run: u64,
    ) -> BoxFuture<'a, Result<Vec<CiArtifact>>> {
        Box::pin(async move {
            let url = format!(
                "{}/actions/runs/{run}/artifacts?limit={PER_PAGE}",
                self.repo_url(full_name)?
            );
            let list = match self.get::<ArtifactList>(token, url).await {
                Ok(list) => list.artifacts.unwrap_or_default(),
                Err(Error::NotFound) => return Err(no_api("list CI artifacts")),
                Err(error) => return Err(error),
            };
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
                    expires_at: set_time(artifact.expires_at),
                    download_url: None,
                })
                .collect();
            // The ones that can still be downloaded first.
            artifacts.sort_by(|a, b| (a.expired, &a.name).cmp(&(b.expired, &b.name)));
            Ok(artifacts)
        })
    }

    /// The server answers with a redirect to a signed link on itself, or
    /// to its storage, which the client follows without the token.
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
            let request = Request::get(url)
                .header("Accept", "*/*")
                .header("User-Agent", "Bonsai")
                .header("Authorization", format!("token {token}"));
            let response = self
                .client
                .download(request, dest)
                .await
                .map_err(|message| Error::Network {
                    host: self.host.clone(),
                    message,
                })?;
            if response.is_success() {
                Ok(())
            } else if response.status == 404 {
                Err(Error::Rejected(
                    "This artifact has expired or was deleted, so the server no longer has it."
                        .into(),
                ))
            } else {
                Err(self.error(&response))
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
            let url = format!("{}/actions/runs/{id}/cancel", self.repo_url(full_name)?);
            match self.send(Request::post(url, ""), Some(token)).await {
                Ok(_) => Ok(()),
                Err(Error::NotFound) => Err(no_api("cancel CI runs")),
                Err(error) => Err(error),
            }
        })
    }

    fn can_start_runs(&self) -> bool {
        true
    }

    /// Gitea lists its workflows; Forgejo doesn't, so the files in the
    /// workflow folder it reads stand in.
    fn workflows<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Workflow>>> {
        Box::pin(async move {
            let repo = self.repo_url(full_name)?;
            match self
                .get::<WorkflowList>(token, format!("{repo}/actions/workflows"))
                .await
            {
                Ok(list) => Ok(list
                    .workflows
                    .into_iter()
                    .filter(|w| w.state.as_deref().is_none_or(|state| state == "active"))
                    .map(|w| Workflow {
                        name: w
                            .name
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| w.id.clone()),
                        id: w.id,
                        path: w.path,
                    })
                    .collect()),
                Err(Error::NotFound) => self.workflow_files(token, &repo).await,
                Err(error) => Err(error),
            }
        })
    }

    /// `workflow` is the workflow's file name, such as `ci.yml`.
    fn start_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        workflow: &'a str,
        branch: &'a str,
        inputs: &'a RunInputs,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!(
                "{}/actions/workflows/{}/dispatches",
                self.repo_url(full_name)?,
                percent_encode(workflow)
            );
            // Both take inputs as a map of strings.
            let mut body = json!({ "ref": branch });
            if !inputs.inputs.is_empty() {
                body["inputs"] = serde_json::Value::Object(inputs.inputs_as_strings());
            }
            match self.send_json(Request::post, token, url, &body).await {
                Ok(_) => Ok(()),
                Err(Error::NotFound) => Err(Error::Rejected(format!(
                    "{} couldn't find {workflow} on {branch}, or can't start workflows through its API.",
                    self.host
                ))),
                Err(error) => Err(error),
            }
        })
    }

    fn pull_request_ref(&self, number: u64) -> Option<String> {
        Some(format!("pull/{number}/head"))
    }
}

/// The workflow folders Forgejo and Gitea read, in the order they look.
const WORKFLOW_DIRS: [&str; 3] = [
    ".forgejo/workflows",
    ".gitea/workflows",
    ".github/workflows",
];

impl<C: HttpClient> Gitea<C> {
    async fn run_jobs(&self, token: &str, repo: &str, id: u64) -> Result<Vec<ActionJob>> {
        let jobs: ActionJobs = self
            .get(token, format!("{repo}/actions/runs/{id}/jobs?limit=50"))
            .await?;
        Ok(jobs.into_vec())
    }

    /// The jobs the repository ran lately, newest first.
    async fn tasks(&self, token: &str, repo: &str) -> Result<Vec<ActionTask>> {
        match self
            .get::<ActionTasks>(token, format!("{repo}/actions/tasks?limit=50"))
            .await
        {
            Ok(list) => Ok(list.workflow_runs),
            Err(Error::NotFound) => Err(Error::Rejected(format!(
                "{} doesn't list CI runs through its API, or Actions is off for this repository.",
                self.host
            ))),
            Err(error) => Err(error),
        }
    }

    /// The checks on commit `sha`, and the runs they were matched to.
    async fn checks_and_runs(
        &self,
        token: &str,
        full_name: &str,
        sha: &str,
    ) -> Result<(Vec<Check>, Vec<CiRun>)> {
        let status: CombinedStatus = self
            .get(
                token,
                format!(
                    "{}/commits/{}/status",
                    self.repo_url(full_name)?,
                    percent_encode(sha)
                ),
            )
            .await?;
        // An Actions job's status links to its run's page, which
        // names the run by its number in the repository; the API
        // knows it by its id, which the list of runs has beside its
        // page. Read only when a status is of Actions, and extra: a
        // server that won't list runs still shows its checks.
        let runs = if status.statuses.iter().any(|s| s.actions_run().is_some()) {
            self.ci_runs(token, full_name, None)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let checks = status
            .statuses
            .into_iter()
            .map(|s| Check {
                run: s.actions_run().and_then(|page| {
                    runs.iter()
                        .find(|run| {
                            // The very page, on this server, and a run
                            // known to be of this commit: one the server
                            // names no commit for could be any.
                            same_page(page, &run.url)
                                && !run.sha.is_empty()
                                && !sha.is_empty()
                                && (run.sha.starts_with(sha) || sha.starts_with(&run.sha))
                        })
                        .map(|run| run.id)
                }),
                job: None,
                state: match s.status.as_str() {
                    "success" => CheckState::Success,
                    "failure" | "error" => CheckState::Failure,
                    "pending" => CheckState::Pending,
                    _ => CheckState::Skipped,
                },
                name: s.context,
                url: s.target_url.filter(|u| !u.is_empty()),
            })
            .collect();
        Ok((checks, runs))
    }

    /// Runs put together from their jobs, for servers that only list those.
    async fn runs_from_tasks(&self, token: &str, repo: &str) -> Result<Vec<CiRun>> {
        Ok(runs_from_tasks(self.tasks(token, repo).await?))
    }

    /// Runs each failed job again on Forgejo, which has no call for them all.
    /// Cancelled jobs count, as on GitHub: a failed job often cancels the
    /// others, and a cancelled run is offered this too.
    async fn rerun_failed_jobs(&self, token: &str, repo: &str, id: u64) -> Result<()> {
        let failed: Vec<u64> = self
            .run_jobs(token, repo, id)
            .await
            .map_err(|error| match error {
                Error::NotFound => no_api("run CI again"),
                error => error,
            })?
            .into_iter()
            .filter(|job| job.state() == CheckState::Failure || job.cancelled())
            .filter_map(|job| job.id)
            .collect();
        let mut started = false;
        for job in failed {
            let url = format!("{repo}/actions/jobs/{job}/rerun");
            match self.send(Request::post(url, ""), Some(token)).await {
                Ok(_) => started = true,
                // A job that needs an earlier failed one already started
                // again with it.
                Err(_) if started => {}
                Err(Error::NotFound) => return Err(no_api("run CI again")),
                Err(error) => return Err(error),
            }
        }
        if started {
            Ok(())
        } else {
            Err(Error::Rejected("No failed jobs to run again.".into()))
        }
    }

    /// The workflow files in the first workflow folder the repository has.
    async fn workflow_files(&self, token: &str, repo: &str) -> Result<Vec<Workflow>> {
        for dir in WORKFLOW_DIRS {
            match self
                .get::<Vec<ContentEntry>>(token, format!("{repo}/contents/{dir}"))
                .await
            {
                Ok(entries) => {
                    return Ok(entries
                        .into_iter()
                        .filter(|entry| {
                            // The servers match these exactly, so `CI.YML`
                            // is not a workflow.
                            entry.kind == "file"
                                && std::path::Path::new(&entry.name)
                                    .extension()
                                    .is_some_and(|ext| ext == "yml" || ext == "yaml")
                        })
                        .map(|entry| Workflow {
                            id: entry.name.clone(),
                            name: entry.name,
                            path: entry.path,
                        })
                        .collect());
                }
                Err(Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Vec::new())
    }
}

fn no_api(what: &str) -> Error {
    Error::Rejected(format!(
        "This server can't {what} through its API. Newer Gitea and Forgejo versions can."
    ))
}

/// How far a run or job has got. Gitea answers like GitHub, with a status
/// (`queued`, `in_progress`, `completed`…) and a conclusion; Forgejo and
/// tasks give the result as the status (`running`, `success`…).
fn action_state(status: &str, conclusion: Option<&str>) -> CheckState {
    match conclusion.filter(|c| !c.is_empty()).unwrap_or(status) {
        "success" => CheckState::Success,
        "failure" | "error" | "timed_out" => CheckState::Failure,
        "cancelled" | "skipped" | "neutral" | "completed" | "unknown" => CheckState::Skipped,
        _ => CheckState::Pending,
    }
}

/// A time, or nothing for an unset one, which the servers send as the
/// Unix epoch or Go's zero time.
fn set_time(time: Option<String>) -> Option<String> {
    time.filter(|t| !t.is_empty() && !t.starts_with("1970-01-01") && !t.starts_with("0001-"))
}

/// Puts tasks (one per job) back together into runs by run number, newest
/// first, at most 30.
fn runs_from_tasks(tasks: Vec<ActionTask>) -> Vec<CiRun> {
    let mut runs: Vec<(CiRun, Vec<CheckState>)> = Vec::new();
    for task in tasks {
        let state = action_state(&task.status, None);
        if let Some((run, states)) = runs.iter_mut().find(|(run, _)| run.id == task.run_number) {
            states.push(state);
            // Tasks come newest first: the last one seen started the run.
            if let Some(time) = set_time(task.created_at) {
                run.created_at = time;
            }
            continue;
        }
        if runs.len() == 30 {
            continue;
        }
        let url = task.url.unwrap_or_default();
        // A job's page is under its run's: `…/actions/runs/7/jobs/0`.
        let url = match url.rfind("/jobs/") {
            Some(at) => url[..at].to_owned(),
            None => url,
        };
        runs.push((
            CiRun {
                awaiting_approval: false,
                id: task.run_number,
                name: task.workflow_id.unwrap_or_else(|| "Workflow".into()),
                title: task.display_title.unwrap_or_default(),
                branch: task.head_branch.unwrap_or_default(),
                sha: task.head_sha.unwrap_or_default(),
                event: task.event.unwrap_or_default(),
                state,
                created_at: set_time(task.created_at).unwrap_or_default(),
                url,
                actor: None,
            },
            vec![state],
        ));
    }
    runs.into_iter()
        .map(|(mut run, states)| {
            run.state = if states.contains(&CheckState::Pending) {
                CheckState::Pending
            } else if states.contains(&CheckState::Failure) {
                CheckState::Failure
            } else if states.contains(&CheckState::Success) {
                CheckState::Success
            } else {
                CheckState::Skipped
            };
            run
        })
        .collect()
}

/// A run's artifacts, as Gitea and Forgejo list them (GitHub's shape).
#[derive(Deserialize)]
struct ArtifactList {
    /// `null` when there are none.
    artifacts: Option<Vec<ArtifactBody>>,
}

#[derive(Deserialize)]
struct ArtifactBody {
    id: u64,
    #[serde(default)]
    name: String,
    size_in_bytes: Option<u64>,
    #[serde(default)]
    expired: bool,
    expires_at: Option<String>,
}

#[derive(Deserialize)]
struct ActionRuns {
    #[serde(default)]
    workflow_runs: Vec<ActionRun>,
}

/// A run as Gitea (GitHub's shape) or Forgejo (its own) sends it. Each
/// server's names are read on their own rather than as aliases, so a server
/// that one day sends both doesn't fail the whole list as a duplicate field.
#[derive(Deserialize)]
struct ActionRun {
    id: u64,
    run_number: Option<u64>,
    index_in_repo: Option<u64>,
    display_title: Option<String>,
    title: Option<String>,
    /// Gitea: `ci.yml@refs/heads/main`.
    path: Option<String>,
    /// Forgejo: `ci.yml`.
    workflow_id: Option<String>,
    head_branch: Option<String>,
    prettyref: Option<String>,
    head_sha: Option<String>,
    commit_sha: Option<String>,
    event: Option<String>,
    #[serde(default)]
    status: String,
    conclusion: Option<String>,
    /// Gitea has no creation time.
    started_at: Option<String>,
    /// Forgejo's creation time.
    created: Option<String>,
    #[serde(default)]
    html_url: String,
    actor: Option<Owner>,
    trigger_actor: Option<Owner>,
    trigger_user: Option<Owner>,
}

impl ActionRun {
    /// The run's number in the repository, which its tasks carry.
    fn number(&self) -> Option<u64> {
        self.run_number.or(self.index_in_repo)
    }

    fn into_run(self) -> CiRun {
        let workflow = self
            .path
            .as_deref()
            .filter(|path| !path.is_empty())
            .or(self.workflow_id.as_deref())
            .map(|path| path.split('@').next().unwrap_or(path))
            .filter(|name| !name.is_empty())
            .unwrap_or("Workflow")
            .to_owned();
        CiRun {
            awaiting_approval: false,
            id: self.id,
            state: action_state(&self.status, self.conclusion.as_deref()),
            title: self
                .display_title
                .filter(|t| !t.is_empty())
                .or(self.title.filter(|t| !t.is_empty()))
                .unwrap_or_else(|| workflow.clone()),
            name: workflow,
            branch: self.head_branch.or(self.prettyref).unwrap_or_default(),
            sha: self.head_sha.or(self.commit_sha).unwrap_or_default(),
            event: self.event.unwrap_or_default(),
            created_at: set_time(self.created)
                .or_else(|| set_time(self.started_at))
                .unwrap_or_default(),
            url: self.html_url,
            actor: self
                .trigger_user
                .or(self.trigger_actor)
                .or(self.actor)
                .map(|user| user.login),
        }
    }
}

/// Gitea wraps a run's jobs like GitHub; Forgejo sends a bare list.
#[derive(Deserialize)]
#[serde(untagged)]
enum ActionJobs {
    Bare(Vec<ActionJob>),
    Wrapped { jobs: Option<Vec<ActionJob>> },
}

impl ActionJobs {
    fn into_vec(self) -> Vec<ActionJob> {
        match self {
            Self::Wrapped { jobs } => jobs.unwrap_or_default(),
            Self::Bare(jobs) => jobs,
        }
    }
}

#[derive(Deserialize)]
struct ActionJob {
    id: Option<u64>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    conclusion: Option<String>,
    html_url: Option<String>,
}

impl ActionJob {
    fn state(&self) -> CheckState {
        action_state(&self.status, self.conclusion.as_deref())
    }

    fn cancelled(&self) -> bool {
        self.conclusion
            .as_deref()
            .filter(|c| !c.is_empty())
            .unwrap_or(&self.status)
            == "cancelled"
    }

    fn into_check(self) -> Check {
        Check {
            run: None,
            state: self.state(),
            name: self.name,
            url: self.html_url.filter(|url| !url.is_empty()),
            job: self.id.map(|id| id.to_string()),
        }
    }
}

#[derive(Deserialize)]
struct ActionTasks {
    #[serde(default)]
    workflow_runs: Vec<ActionTask>,
}

/// One job a runner ran, as `actions/tasks` lists it.
#[derive(Deserialize)]
struct ActionTask {
    #[serde(default)]
    name: String,
    display_title: Option<String>,
    head_branch: Option<String>,
    head_sha: Option<String>,
    event: Option<String>,
    run_number: u64,
    #[serde(default)]
    status: String,
    created_at: Option<String>,
    url: Option<String>,
    workflow_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkflowList {
    #[serde(default)]
    workflows: Vec<WorkflowBody>,
}

#[derive(Deserialize)]
struct WorkflowBody {
    /// The file name, such as `ci.yml`.
    id: String,
    name: Option<String>,
    #[serde(default)]
    path: String,
    state: Option<String>,
}

#[derive(Deserialize)]
struct ContentEntry {
    name: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct ErrorBody {
    message: Option<String>,
}

#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
    full_name: Option<String>,
    avatar_url: Option<String>,
}

/// An organization team, as review requests name it.
#[derive(Deserialize)]
struct TeamBody {
    name: String,
}

/// One of a pull request's reviews, or a request for one.
#[derive(Deserialize)]
struct ReviewBody {
    id: u64,
    user: Option<User>,
    team: Option<TeamBody>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    dismissed: bool,
}

impl ReviewBody {
    fn into_entry(self) -> Option<crate::types::ReviewEntry> {
        let state = match self.state.as_str() {
            _ if self.dismissed => ReviewState::Dismissed,
            "APPROVED" => ReviewState::Approved,
            "REQUEST_CHANGES" => ReviewState::ChangesRequested,
            "COMMENT" => ReviewState::Commented,
            "REQUEST_REVIEW" => ReviewState::Requested,
            // A review still being written, the account's own.
            _ => return None,
        };
        let (reviewer, display_name, avatar_url) = match (self.team, self.user) {
            (Some(team), _) => (Reviewer::team(team.name), None, None),
            (None, Some(user)) => (
                Reviewer::Person(user.login),
                user.full_name.filter(|n| !n.is_empty()),
                user.avatar_url,
            ),
            (None, None) => return None,
        };
        Some(crate::types::ReviewEntry {
            reviewer,
            display_name,
            avatar_url,
            state,
            id: Some(self.id.to_string()),
        })
    }
}

/// The body that asks or stops asking `reviewers`: people by login,
/// teams by name.
fn reviewers_body(reviewers: &[Reviewer]) -> serde_json::Value {
    let (teams, people): (Vec<&Reviewer>, Vec<&Reviewer>) =
        reviewers.iter().partition(|r| r.is_team());
    let mut body = json!({
        "reviewers": people.iter().map(|r| r.key()).collect::<Vec<_>>(),
    });
    if !teams.is_empty() {
        body["team_reviewers"] = json!(teams.iter().map(|r| r.key()).collect::<Vec<_>>());
    }
    body
}

#[derive(Deserialize)]
struct Titled {
    title: String,
}

/// The usernames in a list Gitea may send as `null`.
fn logins(users: Option<Vec<User>>) -> Vec<String> {
    users
        .unwrap_or_default()
        .into_iter()
        .map(|user| user.login)
        .collect()
}

impl User {
    fn into_person(self) -> Person {
        Person {
            username: self.login,
            display_name: self.full_name.filter(|n| !n.is_empty()),
            avatar_url: self.avatar_url,
        }
    }
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

#[derive(Deserialize)]
struct LabelBody {
    #[serde(default)]
    id: u64,
    name: String,
    color: Option<String>,
}

impl LabelBody {
    fn into_label(self) -> Label {
        Label {
            name: self.name,
            color: self
                .color
                .map(|c| c.trim_start_matches('#').to_ascii_lowercase())
                .filter(|c| c.len() == 6),
        }
    }
}

#[derive(Deserialize)]
struct CommentBody {
    #[serde(default)]
    id: u64,
    user: Option<User>,
    body: Option<String>,
    created_at: String,
}

/// A review, for the message written with it.
#[derive(Deserialize)]
struct ReviewMessage {
    user: Option<User>,
    body: Option<String>,
    #[serde(default)]
    state: String,
    submitted_at: Option<String>,
}

impl ReviewMessage {
    /// The review's message as a comment; `None` for a review without
    /// words, or one still being written or only asked for. It has no
    /// id: a review's message isn't edited, deleted or reacted to as a
    /// comment is.
    fn into_comment(self) -> Option<Comment> {
        let body = self.body.filter(|body| !body.trim().is_empty())?;
        if matches!(self.state.as_str(), "PENDING" | "REQUEST_REVIEW") {
            return None;
        }
        Some(Comment {
            id: String::new(),
            author: self.user?.into_person(),
            body,
            created_at: self.submitted_at?,
            reactions: Vec::new(),
        })
    }
}

impl CommentBody {
    fn into_comment(self) -> Comment {
        Comment {
            id: crate::types::comment_id(self.id),
            author: self.user.map_or_default(User::into_person),
            body: self.body.unwrap_or_default(),
            created_at: self.created_at,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct ReactionBody {
    content: String,
    user: Option<ReactionUser>,
}

#[derive(Deserialize)]
struct ReactionUser {
    login: String,
}

#[derive(Deserialize)]
struct Review {
    id: u64,
    #[serde(default)]
    comments_count: u32,
}

#[derive(Deserialize)]
struct ReviewComment {
    id: u64,
    path: String,
    /// The new file's line, or 0.
    #[serde(default)]
    position: u32,
    /// The old file's line, or 0.
    #[serde(default)]
    original_position: u32,
    user: Option<User>,
    body: Option<String>,
    created_at: String,
    /// The review it is in, which a reply made on the website joins.
    #[serde(default)]
    pull_request_review_id: Option<u64>,
    /// Who resolved its conversation, once someone has.
    #[serde(default)]
    resolver: Option<serde_json::Value>,
}

/// Review comments, oldest first, as line comments in the conversations
/// Gitea shows them in: the comments of one review on one line of one
/// file are a conversation (a reply on the website joins the review of
/// the comment it answers), resolved once its first comment is. The API
/// names no thread, so each goes by its first comment's id.
fn conversations(comments: Vec<ReviewComment>) -> Vec<LineComment> {
    // Each conversation's place, with its first comment's id and whether
    // that is resolved.
    let mut seen: std::collections::HashMap<(u64, String, u32, u32), (u64, bool)> =
        std::collections::HashMap::new();
    comments
        .into_iter()
        .map(|comment| {
            let resolved = comment.resolver.as_ref().is_some_and(|r| !r.is_null());
            // A comment that names no review stands alone.
            let Some(review) = comment.pull_request_review_id.filter(|id| *id > 0) else {
                let mut alone = comment.into_line_comment();
                alone.resolved = resolved;
                return alone;
            };
            let place = (
                review,
                comment.path.clone(),
                comment.position,
                comment.original_position,
            );
            let (thread, resolved) = *seen.entry(place).or_insert((comment.id, resolved));
            let mut line = comment.into_line_comment();
            line.thread = thread.to_string();
            line.resolved = resolved;
            line
        })
        .collect()
}

impl ReviewComment {
    fn into_line_comment(self) -> LineComment {
        let line = (self.position > 0).then_some(self.position);
        LineComment {
            start_line: None,
            old_start_line: None,
            path: self.path,
            old_line: line
                .is_none()
                .then_some(self.original_position)
                .filter(|&n| n > 0),
            line,
            // Gitea's API names no thread: see [`conversations`].
            thread: self.id.to_string(),
            resolved: false,
            comment: CommentBody {
                id: 0,
                user: self.user,
                body: self.body,
                created_at: self.created_at,
            }
            .into_comment(),
        }
    }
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
struct PullFile {
    filename: String,
    previous_filename: Option<String>,
    status: String,
    #[serde(default)]
    additions: u32,
    #[serde(default)]
    deletions: u32,
}

/// An Actions run's page in a status's link to one of its jobs,
/// `…/ada/engine/actions/runs/7/jobs/1`: the link up to the run's
/// number, `…/ada/engine/actions/runs/7`, with whatever host it has
/// (none on some servers).
fn actions_run_page(url: &str) -> Option<&str> {
    let at = url.find("/actions/runs/")?;
    let rest = &url[at + "/actions/runs/".len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0).then(|| &url[..at + "/actions/runs/".len() + digits])
}

/// A link without its scheme and host: its path. A link that has none
/// is one already.
fn path_of(url: &str) -> &str {
    match url.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |at| &rest[at..]),
        None => url,
    }
}

/// Whether `page`, a run's page from a status's link
/// ([`actions_run_page`]), is the page at `run_url`, a listed run's
/// own: the whole path, so run 7 of another repository isn't this
/// one's run 7, and the same server when the link names one.
fn same_page(page: &str, run_url: &str) -> bool {
    let run_url = run_url.trim_end_matches('/');
    if page.contains("://") {
        page == run_url
    } else {
        // A path from the server's root.
        page.starts_with('/') && page == path_of(run_url)
    }
}

/// Whether `run`, on a pull request's head commit, is pull request
/// `number`'s: made for a pull request and not for another one, or for
/// `source`, the branch it comes from when that is in this repository.
fn run_is_of_pull(run: &CiRun, number: u64, source: Option<&str>) -> bool {
    if run.event.starts_with("pull_request") {
        // Its ref, where the server says one: `refs/pull/7/head`, or
        // `#7` as Forgejo writes it. Gitea leaves it out, or names the
        // branch the pull request comes from.
        let named = run
            .branch
            .strip_prefix('#')
            .or_else(|| {
                let rest = run.branch.strip_prefix("refs/pull/")?;
                rest.split('/').next()
            })
            .map(str::parse::<u64>);
        return match named {
            Some(of) => of == Ok(number),
            None => true,
        };
    }
    // A push to its branch; not a tag's, a schedule's or one somebody
    // dispatched.
    run.event == "push" && source.is_some_and(|source| run.branch == source)
}

#[derive(Deserialize)]
struct CombinedStatus {
    #[serde(default)]
    statuses: Vec<CommitStatus>,
}

#[derive(Deserialize)]
struct CommitStatus {
    context: String,
    status: String,
    target_url: Option<String>,
}

impl CommitStatus {
    /// The end of the page of the Actions run this status is a job of.
    fn actions_run(&self) -> Option<&str> {
        self.target_url.as_deref().and_then(actions_run_page)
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
            upload_url: None,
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
struct FullName {
    full_name: String,
}

#[derive(Deserialize)]
struct PullRef {
    #[serde(rename = "ref")]
    name: String,
    sha: Option<String>,
    repo: Option<FullName>,
    /// The branch's name again: unlike GitHub's, Gitea's label has no
    /// `owner:` in front, so it doesn't say whose fork a gone one was.
    label: Option<String>,
}

/// Where a pull request comes from, and nothing else of it.
#[derive(Deserialize)]
struct PullHead {
    head: PullRef,
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    title: String,
    body: Option<String>,
    user: Option<User>,
    state: String,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    draft: bool,
    head: PullRef,
    base: PullRef,
    #[serde(default)]
    labels: Vec<LabelBody>,
    #[serde(default)]
    requested_reviewers: Option<Vec<User>>,
    /// Since Gitea 1.23.
    #[serde(default)]
    requested_reviewers_teams: Option<Vec<TeamBody>>,
    #[serde(default)]
    assignees: Option<Vec<User>>,
    milestone: Option<MilestoneBody>,
    comments: Option<u32>,
    created_at: String,
    updated_at: String,
    html_url: String,
}

#[derive(Deserialize)]
struct MilestoneBody {
    id: u64,
    title: String,
    /// RFC 3339.
    due_on: Option<String>,
}

impl MilestoneBody {
    fn into_milestone(self) -> Milestone {
        Milestone {
            id: self.id,
            title: self.title,
            due_on: self.due_on.map(|due| due.chars().take(10).collect()),
        }
    }
}

impl Pull {
    fn into_pull_request(self, full_name: &str) -> PullRequest {
        let wip = ["WIP:", "[WIP]"]
            .iter()
            .any(|prefix| self.title.to_ascii_uppercase().starts_with(prefix));
        let state = match (self.state.as_str(), self.merged, self.draft || wip) {
            (_, true, _) => ItemState::Merged,
            ("closed", ..) => ItemState::Closed,
            (_, _, true) => ItemState::Draft,
            _ => ItemState::Open,
        };
        PullRequest {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            author: self.user.map_or_default(User::into_person),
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
            auto_merge: false,
            labels: self.labels.into_iter().map(LabelBody::into_label).collect(),
            reviewers: self
                .requested_reviewers
                .unwrap_or_default()
                .into_iter()
                .map(|r| Reviewer::Person(r.login))
                .chain(
                    self.requested_reviewers_teams
                        .unwrap_or_default()
                        .into_iter()
                        .map(|team| Reviewer::team(team.name)),
                )
                .collect(),
            assignees: logins(self.assignees),
            milestone: self.milestone.map(MilestoneBody::into_milestone),
            comments: self.comments,
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.html_url,
        }
    }
}

#[derive(Deserialize)]
struct SearchedIssue {
    #[serde(flatten)]
    issue: IssueBody,
    repository: Option<SearchedRepository>,
}

#[derive(Deserialize)]
struct SearchedRepository {
    full_name: String,
}

impl SearchedIssue {
    fn into_involved(self) -> InvolvedPull {
        let draft = self
            .issue
            .pull_request
            .as_ref()
            .and_then(|p| p.get("draft"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let issue = self.issue.into_issue();
        InvolvedPull {
            repository: self.repository.map_or_default(|r| r.full_name),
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
struct IssueBody {
    number: u64,
    title: String,
    body: Option<String>,
    user: Option<User>,
    state: String,
    #[serde(default)]
    labels: Vec<LabelBody>,
    #[serde(default)]
    assignees: Option<Vec<User>>,
    milestone: Option<MilestoneBody>,
    comments: Option<u32>,
    created_at: String,
    updated_at: String,
    html_url: String,
    pull_request: Option<serde_json::Value>,
}

impl IssueBody {
    fn into_issue(self) -> Issue {
        Issue {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            author: self.user.map_or_default(User::into_person),
            state: if self.state == "closed" {
                ItemState::Closed
            } else {
                ItemState::Open
            },
            labels: self.labels.into_iter().map(LabelBody::into_label).collect(),
            assignees: logins(self.assignees),
            milestone: self.milestone.map(MilestoneBody::into_milestone),
            comments: self.comments,
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.html_url,
            not_planned: false,
            kinds: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct SearchResults {
    #[serde(default)]
    data: Vec<Repo>,
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
    name: String,
    owner: Owner,
    description: Option<String>,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    fork: bool,
    #[serde(default)]
    archived: bool,
    default_branch: Option<String>,
    clone_url: String,
    ssh_url: Option<String>,
    html_url: String,
    updated_at: Option<String>,
    stars_count: Option<u64>,
    language: Option<String>,
}

/// An organization: `username` is its path, called `name` too on newer
/// servers.
#[derive(Deserialize)]
struct Organization {
    #[serde(default)]
    id: u64,
    username: Option<String>,
    name: Option<String>,
}

impl Organization {
    fn into_path(self) -> Option<String> {
        self.username.or(self.name).filter(|path| !path.is_empty())
    }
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
            default_branch: self.default_branch.filter(|b| !b.is_empty()),
            clone_https: self.clone_url,
            clone_ssh: self.ssh_url.filter(|s| !s.is_empty()),
            web_url: self.html_url,
            updated_at: self.updated_at,
            stars: self.stars_count,
            language: self.language.filter(|l| !l.is_empty()),
        }
    }
}

#[derive(Deserialize)]
struct ThreadBody {
    id: u64,
    updated_at: String,
    subject: ThreadSubject,
    repository: Option<ThreadRepository>,
}

/// A notification thread, about `full_name` when it's known already.
fn thread_notification(thread: ThreadBody, full_name: Option<&str>) -> Notification {
    let subject = match thread.subject.kind.as_str() {
        "Pull" => NotificationSubject::PullRequest,
        "Issue" => NotificationSubject::Issue,
        "Commit" => NotificationSubject::Commit,
        _ => NotificationSubject::Other,
    };
    let number = match subject {
        NotificationSubject::PullRequest | NotificationSubject::Issue => thread
            .subject
            .url
            .as_deref()
            .and_then(|url| url.rsplit('/').next())
            .and_then(|last| last.parse().ok()),
        _ => None,
    };
    let reason = match thread.subject.state.as_deref() {
        Some("closed") => "Closed",
        Some("merged") => "Merged",
        _ => "Updated",
    };
    let (repository, repository_url) = match thread.repository {
        Some(repository) => (
            Some(repository.full_name),
            repository.html_url.filter(|url| !url.is_empty()),
        ),
        None => (full_name.map(str::to_owned), None),
    };
    Notification {
        id: thread.id.to_string(),
        title: thread.subject.title,
        subject,
        number,
        reason: reason.to_owned(),
        web_url: thread.subject.html_url.filter(|url| !url.is_empty()),
        updated_at: thread.updated_at,
        repository,
        repository_url,
    }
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
    html_url: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    state: Option<String>,
}

/// The scopes in Gitea's and Forgejo's refusal of a token without them:
/// "token does not have at least one of required scope(s), required=[write:repository], token scope=read:repository",
/// or in older versions "…required scope(s): [write:repository]".
fn required_scopes(message: &str) -> Option<Vec<String>> {
    let rest = message.strip_prefix("token does not have at least one of required scope(s)")?;
    let list = rest.split_once('[')?.1.split_once(']')?.0;
    let scopes = crate::token::scope_list(list);
    (!scopes.is_empty()).then_some(scopes)
}

#[cfg(test)]
mod tests {
    use super::split_diff;

    #[test]
    fn splits_a_diff_by_file() {
        let diff = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\ndiff --git a/b c.rs b/b c.rs\nnew file mode 100644\n--- /dev/null\n+++ b/b c.rs\n@@ -0,0 +1 @@\n+hi\n";
        let files = split_diff(diff);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0], ("a.rs".into(), "@@ -1 +1 @@\n-old\n+new".into()));
        assert_eq!(files[1].0, "b c.rs");
        assert_eq!(files[1].1, "@@ -0,0 +1 @@\n+hi");
    }
}

/// One entry of `issues/N/timeline`; comments are read separately.
#[derive(Deserialize)]
struct TimelineEntry {
    #[serde(rename = "type")]
    kind: String,
    user: Option<EventUser>,
    created_at: String,
    #[serde(default)]
    body: String,
    label: Option<EventNamed>,
    assignee: Option<EventUser>,
    #[serde(default)]
    removed_assignee: bool,
    milestone: Option<EventTitled>,
    old_milestone: Option<EventTitled>,
    #[serde(default)]
    old_title: String,
    #[serde(default)]
    new_title: String,
}

#[derive(Deserialize)]
struct EventUser {
    login: String,
}

#[derive(Deserialize)]
struct EventNamed {
    name: String,
}

#[derive(Deserialize)]
struct EventTitled {
    title: String,
}

impl TimelineEntry {
    fn into_event(self) -> Option<TimelineEvent> {
        let kind = match self.kind.as_str() {
            // Gitea marks an added label with "1" and a removed one with "".
            "label" if self.body == "1" => EventKind::Labeled(self.label?.name),
            "label" => EventKind::Unlabeled(self.label?.name),
            "assignees" if self.removed_assignee => EventKind::Unassigned(self.assignee?.login),
            "assignees" => EventKind::Assigned(self.assignee?.login),
            "review_request" if !self.removed_assignee => {
                EventKind::ReviewRequested(self.assignee?.login)
            }
            "milestone" => match (self.milestone, self.old_milestone) {
                (Some(milestone), _) if !milestone.title.is_empty() => {
                    EventKind::Milestoned(milestone.title)
                }
                (_, Some(old)) => EventKind::Demilestoned(old.title),
                _ => return None,
            },
            "change_title" => EventKind::Renamed {
                from: self.old_title,
                to: self.new_title,
            },
            "close" => EventKind::Closed,
            "reopen" => EventKind::Reopened,
            "merge_pull" => EventKind::Merged,
            "delete_branch" => EventKind::BranchDeleted,
            "lock" => EventKind::Locked,
            "unlock" => EventKind::Unlocked,
            _ => return None,
        };
        Some(TimelineEvent {
            actor: self.user.map_or_default(|u| u.login),
            created_at: self.created_at,
            kind,
        })
    }
}
