//! Azure DevOps Services (`dev.azure.com`): REST 7.1 with a personal access
//! token, sent as Basic auth with an empty user name.
//!
//! A repository's full name is `organization/project/repository`. The
//! account remembers one organization, in its API URL, for listing
//! repositories; everything else reads the organization from the full name.

mod readiness;
mod work_items;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Account, BoxFuture, Capabilities, ChangedFile, Check, CheckState, CiRun, Comment, Error,
    FileChange, HttpClient, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, Label, LineComment,
    LineTarget, MergeMethod, NewIssue, NewPullRequest, NewRepository, Page, Person, Provider,
    ProviderKind, PullCommit, PullRequest, RemoteRepository, RepositoryQuery, Request, Response,
    Result, StateFilter, Verdict, commit_title, percent_encode,
};

/// The web and API host.
pub const HOST: &str = "dev.azure.com";
const BASE: &str = "https://dev.azure.com";
const VERSION: &str = "api-version=7.1";
const PER_PAGE: u32 = 50;
/// The identity Azure DevOps gives a request it doesn't know the sender of.
const ANONYMOUS: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

pub struct AzureDevOps<C> {
    client: C,
    /// The organization repositories are listed from, when known.
    organization: Option<String>,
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

/// The web page of a repository named `organization/project/repository`.
#[must_use]
pub fn web_home(full_name: &str) -> String {
    let path = full_name.split('/').map(percent_encode).collect::<Vec<_>>();
    match path.as_slice() {
        [org, project, repo] => format!("{BASE}/{org}/{project}/_git/{repo}"),
        _ => format!("{BASE}/{}", path.join("/")),
    }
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

/// `https://dev.azure.com/{org}/{project}/_apis`.
fn project_api(full_name: &str) -> Result<String> {
    let (org, project, _) = parts(full_name)?;
    Ok(format!(
        "{BASE}/{}/{}/_apis",
        percent_encode(org),
        percent_encode(project)
    ))
}

/// The repository's API URL; the API takes its name in place of its id.
fn repo_api(full_name: &str) -> Result<String> {
    let (_, _, repo) = parts(full_name)?;
    Ok(format!(
        "{}/git/repositories/{}",
        project_api(full_name)?,
        percent_encode(repo)
    ))
}

fn pull_api(full_name: &str, number: u64) -> Result<String> {
    Ok(format!("{}/pullRequests/{number}", repo_api(full_name)?))
}

fn strip_heads(name: &str) -> String {
    name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()
}

impl<C: HttpClient> AzureDevOps<C> {
    /// `host` is `dev.azure.com/{organization}`, or just `dev.azure.com`
    /// when only repository-scoped calls are made.
    pub fn new(client: C, host: &str) -> Self {
        Self {
            client,
            organization: organization(host),
        }
    }

    async fn send(&self, request: Request, token: &str, accept: &str) -> Result<Response> {
        let request = request
            .header("Accept", accept)
            .header("User-Agent", "Bonsai")
            .header(
                "Authorization",
                format!("Basic {}", STANDARD.encode(format!(":{token}"))),
            );
        let response = self
            .client
            .send(request)
            .await
            .map_err(|message| Error::Network {
                host: HOST.to_owned(),
                message,
            })?;
        // A token Azure DevOps doesn't take gets its sign-in page, not an
        // error: with 203, as a redirect, or as the page a followed
        // redirect ends on.
        let html = response
            .header("Content-Type")
            .is_some_and(|kind| kind.trim_start().starts_with("text/html"));
        if matches!(response.status, 203 | 302) || (html && response.is_success()) {
            return Err(Error::Unauthorized(HOST.to_owned()));
        }
        if response.is_success() {
            Ok(response)
        } else {
            Err(error(&response))
        }
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, token: &str, url: String) -> Result<T> {
        let response = self
            .send(Request::get(url), token, "application/json")
            .await?;
        parse(&response.body)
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
        parse(&response.body)
    }

    async fn me(&self, token: &str, org: &str) -> Result<Identity> {
        let data: ConnectionData = self
            .get(
                token,
                format!("{BASE}/{}/_apis/connectionData", percent_encode(org)),
            )
            .await?;
        data.authenticated_user
            // Without a token it takes, Azure DevOps answers as Anonymous.
            .filter(|user| !user.id.is_empty() && user.id != ANONYMOUS)
            .ok_or_else(|| Error::Unauthorized(HOST.to_owned()))
    }

    fn organization(&self) -> Result<&str> {
        self.organization.as_deref().ok_or_else(|| {
            Error::Rejected(
                "This Azure DevOps account has no organization. Connect it again in Accounts."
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
                    "{BASE}/{}/_apis/git/repositories?{VERSION}",
                    percent_encode(org)
                ),
            )
            .await?;
        let search = query.search.trim().to_lowercase();
        let mut items: Vec<RemoteRepository> = list
            .value
            .into_iter()
            .filter(|repo| !repo.is_disabled)
            .map(|repo| repo.into_remote(org))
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
            repo_api(full_name)?
        );
        let list: List<Pull> = self.get(token, url).await?;
        let full = u32::try_from(list.value.len()).unwrap_or(u32::MAX) >= PER_PAGE;
        Ok(Page {
            items: list
                .value
                .into_iter()
                .map(|pull| pull.into_pull_request(full_name))
                .filter(|pull| query.state.keeps(pull.state))
                .collect(),
            next: full.then(|| skip.saturating_add(PER_PAGE).to_string()),
        })
    }

    async fn pull(&self, token: &str, full_name: &str, number: u64) -> Result<Pull> {
        self.get(token, format!("{}?{VERSION}", pull_api(full_name, number)?))
            .await
    }

    async fn threads(&self, token: &str, full_name: &str, number: u64) -> Result<Vec<Thread>> {
        let list: List<Thread> = self
            .get(
                token,
                format!("{}/threads?{VERSION}", pull_api(full_name, number)?),
            )
            .await?;
        Ok(list
            .value
            .into_iter()
            .filter(|thread| !thread.is_deleted)
            .collect())
    }

    async fn new_thread(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        body: &str,
        context: Option<serde_json::Value>,
    ) -> Result<Thread> {
        let mut thread = json!({
            "comments": [{ "parentCommentId": 0, "content": body, "commentType": 1 }],
            "status": 1,
        });
        if let Some(context) = context {
            thread["threadContext"] = context;
        }
        self.send_json(
            Request::post,
            token,
            format!("{}/threads?{VERSION}", pull_api(full_name, number)?),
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
            format!("{}?{VERSION}", pull_api(full_name, number)?),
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
            .get(token, format!("{}?{VERSION}", repo_api(full_name)?))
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
            project_api(full_name)?,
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

    fn build_url(full_name: &str, id: u64) -> Result<String> {
        Ok(format!("{}/build/builds/{id}", project_api(full_name)?))
    }
}

fn error(response: &Response) -> Error {
    let message = serde_json::from_slice::<ErrorBody>(&response.body)
        .ok()
        .and_then(|body| body.message)
        .filter(|message| !message.is_empty());
    match response.status {
        401 => Error::Unauthorized(HOST.to_owned()),
        404 => Error::NotFound,
        429 => Error::RateLimited(HOST.to_owned(), None),
        400 | 403 | 409 | 422 => match message {
            Some(message) => Error::Rejected(message),
            None => Error::Status {
                host: HOST.to_owned(),
                status: response.status,
            },
        },
        status => Error::Status {
            host: HOST.to_owned(),
            status,
        },
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|error| Error::Parse {
        host: HOST.to_owned(),
        message: error.to_string(),
    })
}

/// Adds a check for the latest of each pipeline in `builds` (newest first),
/// of those on commit `sha` when given, unless one by its name is there.
fn add_builds(checks: &mut Vec<Check>, full_name: &str, builds: Vec<Build>, sha: Option<&str>) {
    for build in builds {
        if sha.is_some_and(|sha| build.source_version.as_deref() != Some(sha)) {
            continue;
        }
        let name = build.name();
        if checks.iter().any(|c| c.name == name) {
            continue;
        }
        checks.push(Check {
            state: build_state(&build.status, build.result.as_deref()),
            url: Some(build.web_url(full_name)),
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
                host: HOST.to_owned(),
                api_url: format!("{BASE}/{org}"),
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
                .get(token, format!("{}?{VERSION}", repo_api(full_name)?))
                .await?;
            Ok(repo.into_remote(org))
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
        organization(&account.api_url).unwrap_or_else(|| account.username.clone())
    }

    fn pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<PullRequest>>> {
        Box::pin(self.list_pulls(token, full_name, query))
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
                    format!("{}/pullrequests?{VERSION}", repo_api(full_name)?),
                    &body,
                )
                .await?;
            Ok(pull.into_pull_request(full_name))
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
            let mut comments: Vec<Comment> = self
                .threads(token, full_name, number)
                .await?
                .into_iter()
                .filter(|thread| thread.file_path().is_none())
                .flat_map(|thread| {
                    let id = thread.id;
                    thread
                        .comments
                        .into_iter()
                        .filter(ThreadComment::is_text)
                        .map(move |comment| comment.into_comment(id))
                })
                .collect();
            comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            comments.truncate(100);
            Ok(comments)
        })
    }

    fn merge_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        method: MergeMethod,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // Completing names the head commit the merge is for.
            let pull = self.pull(token, full_name, number).await?;
            let Some(head) = pull.last_merge_source_commit.map(|c| c.commit_id) else {
                return Err(Error::Rejected(
                    "Azure DevOps hasn't finished preparing this pull request. Try again in a moment."
                        .to_owned(),
                ));
            };
            let strategy = match method {
                MergeMethod::Merge => "noFastForward",
                MergeMethod::Squash => "squash",
                MergeMethod::Rebase => "rebase",
            };
            let body = json!({
                "status": "completed",
                "lastMergeSourceCommit": { "commitId": head },
                "completionOptions": { "mergeStrategy": strategy },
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
                _ => Ok(()),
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
                        pull_api(full_name, number)?,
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
            let mut comments: Vec<LineComment> = self
                .threads(token, full_name, number)
                .await?
                .into_iter()
                .flat_map(Thread::into_line_comments)
                .collect();
            comments.sort_by(|a, b| a.comment.created_at.cmp(&b.comment.created_at));
            comments.truncate(100);
            Ok(comments)
        })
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
            let context = match (target.new_line, target.old_line) {
                (Some(line), _) => json!({
                    "filePath": format!("/{}", target.path),
                    "rightFileStart": position(line),
                    "rightFileEnd": position(line),
                }),
                (None, Some(line)) => json!({
                    "filePath": format!("/{}", target.old_path.as_ref().unwrap_or(&target.path)),
                    "leftFileStart": position(line),
                    "leftFileEnd": position(line),
                }),
                (None, None) => {
                    return Err(Error::Rejected("Pick a line to comment on.".to_owned()));
                }
            };
            let thread = self
                .new_thread(token, full_name, number, body, Some(context))
                .await?;
            thread
                .into_line_comments()
                .into_iter()
                .next()
                .ok_or_else(|| Error::Parse {
                    host: HOST.to_owned(),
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
                        pull_api(full_name, number)?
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
                    format!("{}/threads/{id}?{VERSION}", pull_api(full_name, number)?),
                    &json!({ "status": if resolved { "fixed" } else { "active" } }),
                )
                .await?;
            Ok(())
        })
    }

    fn changed_files<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<ChangedFile>>> {
        Box::pin(async move {
            let pull = pull_api(full_name, number)?;
            let iterations: List<Iteration> = self
                .get(token, format!("{pull}/iterations?{VERSION}"))
                .await?;
            let Some(last) = iterations.value.iter().map(|i| i.id).max() else {
                return Ok(Vec::new());
            };
            let changes: IterationChanges = self
                .get(
                    token,
                    format!("{pull}/iterations/{last}/changes?$top=100&{VERSION}"),
                )
                .await?;
            Ok(changes
                .change_entries
                .into_iter()
                .filter_map(Change::into_changed_file)
                .collect())
        })
    }

    fn pull_commits<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Vec<PullCommit>>> {
        Box::pin(async move {
            let list: List<CommitRef> = self
                .get(
                    token,
                    format!(
                        "{}/commits?$top=100&{VERSION}",
                        pull_api(full_name, number)?
                    ),
                )
                .await?;
            let home = web_home(full_name);
            let mut commits: Vec<PullCommit> = list
                .value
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
            Ok(commits)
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
            add_builds(&mut checks, full_name, builds, Some(sha));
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
            add_builds(&mut checks, full_name, builds, None);
            // Pipelines that ran on the head commit itself, as on a push.
            let builds = self.builds_of(token, full_name, &repo, None, 50).await?;
            add_builds(&mut checks, full_name, builds, Some(sha));
            // Statuses other services posted to the pull request.
            let mut statuses: Vec<PullStatus> = self
                .get::<List<PullStatus>>(
                    token,
                    format!("{}/statuses?{VERSION}", pull_api(full_name, number)?),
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

    fn merge_readiness<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<crate::MergeReadiness>>> {
        Box::pin(self.readiness(token, full_name, number))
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
                .map(|build| build.into_run(full_name))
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
                    format!("{}/timeline?{VERSION}", Self::build_url(full_name, id)?),
                )
                .await?;
            let web = format!(
                "{}/_build/results?buildId={id}",
                web_home(full_name)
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
                        Self::build_url(full_name, run)?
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
            let url = Self::build_url(full_name, id)?;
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
                    format!("{}/build/builds?{VERSION}", project_api(full_name)?),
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
                    format!("{}?{VERSION}", Self::build_url(full_name, id)?),
                    &json!({ "status": "cancelling" }),
                )
                .await?;
            Ok(())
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
                    host: HOST.to_owned(),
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
struct ErrorBody {
    message: Option<String>,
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
    fn into_remote(self, org: &str) -> RemoteRepository {
        let full_name = format!("{org}/{}/{}", self.project.name, self.name);
        let home = web_home(&full_name);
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
    vote: i32,
    display_name: Option<String>,
    unique_name: Option<String>,
    #[serde(default)]
    has_declined: bool,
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
}

impl Pull {
    fn into_pull_request(self, full_name: &str) -> PullRequest {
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
            head_fork: None,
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
                .into_iter()
                .filter(|r| r.vote == 0 && !r.has_declined)
                .filter_map(|r| r.unique_name.or(r.display_name))
                .collect(),
            assignees: Vec::new(),
            milestone: None,
            comments: None,
            updated_at: self
                .closed_date
                .unwrap_or_else(|| self.creation_date.clone()),
            created_at: self.creation_date,
            web_url: format!("{}/pullrequest/{}", web_home(full_name), self.id),
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
struct Position {
    line: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadContext {
    file_path: Option<String>,
    left_file_start: Option<Position>,
    right_file_start: Option<Position>,
    right_file_end: Option<Position>,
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
    status: Option<String>,
    #[serde(rename = "threadContext")]
    context: Option<ThreadContext>,
    #[serde(default)]
    is_deleted: bool,
}

impl Thread {
    fn file_path(&self) -> Option<&str> {
        self.context
            .as_ref()?
            .file_path
            .as_deref()
            .filter(|p| !p.is_empty())
    }

    fn into_line_comments(self) -> Vec<LineComment> {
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
        let old_line = context
            .and_then(|c| c.left_file_start)
            .map(|p| p.line)
            .filter(|_| line.is_none());
        let start_line = start.filter(|s| Some(*s) != line);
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
}

#[derive(Deserialize)]
struct ChangeItem {
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    item: Option<ChangeItem>,
    #[serde(rename = "changeType", default)]
    kind: String,
    original_path: Option<String>,
}

impl Change {
    fn into_changed_file(self) -> Option<ChangedFile> {
        let path = self.item?.path?.trim_start_matches('/').to_owned();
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
        Some(ChangedFile {
            old_path: self
                .original_path
                .map(|p| p.trim_start_matches('/').to_owned())
                .filter(|_| change == FileChange::Renamed),
            path,
            change,
            additions: 0,
            deletions: 0,
            patch: None,
        })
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
    fn name(&self) -> String {
        self.definition
            .as_ref()
            .and_then(|d| d.name.clone())
            .unwrap_or_else(|| "Pipeline".to_owned())
    }

    fn web_url(&self, full_name: &str) -> String {
        self.links
            .as_ref()
            .and_then(|l| l.web.as_ref())
            .map_or_else(
                || {
                    let home = web_home(full_name);
                    let project = home.split("/_git/").next().unwrap_or_default();
                    format!("{project}/_build/results?buildId={}", self.id)
                },
                |w| w.href.clone(),
            )
    }

    fn into_run(self, full_name: &str) -> CiRun {
        CiRun {
            id: self.id,
            name: self.name(),
            url: self.web_url(full_name),
            title: self
                .trigger_info
                .get("ci.message")
                .map(|m| commit_title(m))
                .filter(|m| !m.is_empty())
                .or(self.number)
                .unwrap_or_default(),
            branch: self
                .source_branch
                .as_deref()
                .map(strip_heads)
                .unwrap_or_default(),
            sha: self.source_version.unwrap_or_default(),
            event: self.reason.unwrap_or_default(),
            state: build_state(&self.status, self.result.as_deref()),
            created_at: self.queue_time.unwrap_or_default(),
            actor: self.requested_for.and_then(|p| p.display_name),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn names_the_web_home() {
        assert_eq!(
            web_home("fabrikam/Fiber Cloud/app"),
            "https://dev.azure.com/fabrikam/Fiber%20Cloud/_git/app"
        );
        assert!(parts("fabrikam/app").is_err());
    }
}
