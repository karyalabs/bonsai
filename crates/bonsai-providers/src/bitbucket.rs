//! Bitbucket Cloud: OAuth 2 or an Atlassian API token, and the 2.0 API.

mod inbox;

use std::collections::VecDeque;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::stream::{self, StreamExt as _};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Account, BITBUCKET_CUSTOM, BoxFuture, Capabilities, ChangedFile, ChangedFiles, Check,
    CheckState, CiRun, Comment, Discussion, Error, EventKind, FileChange, HttpClient, InvolvedPull,
    Involvement, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, KeyUse, Label, LineComment,
    LineTarget, MergeMethod, MergeOptions, NewIssue, NewPullRequest, NewRepository, Notification,
    NotificationPoll, Page, Person, Provider, ProviderKind, PullCommit, PullCommits, PullRequest,
    RemoteRepository, RepositoryQuery, Request, Response, Result, ReviewState, Reviewer,
    ReviewerStatus, RunInputs, StateFilter, TimelineEvent, Verdict, Workflow, form_encode,
    oauth::Tokens,
    percent_encode,
    token::{Expiry, TokenInfo, TokenKind},
};

const HOST: &str = "bitbucket.org";
const API: &str = "https://api.bitbucket.org/2.0";
const PER_PAGE: u32 = 50;
/// The most workspaces searched for the account's own pull requests, and
/// the most pages of repositories read for one page of the list.
const MAX_WORKSPACES: usize = 20;
/// How many of them are asked at once.
const WORKSPACES_AT_ONCE: usize = 5;
/// The most pages of 100 members read to find a reviewer by name.
const MAX_MEMBER_PAGES: usize = 10;

/// How a request authenticates.
#[derive(Clone, PartialEq, Eq)]
pub enum BitbucketCredential {
    /// An OAuth access token. Git sends it as the password for the user
    /// `x-token-auth`.
    OAuth(String),
    /// An Atlassian API token: the API takes the account's email and the
    /// token; Git takes the Bitbucket username and the token.
    ApiToken { email: String, token: String },
}

impl std::fmt::Debug for BitbucketCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OAuth(_) => f.write_str("OAuth(***)"),
            Self::ApiToken { email, .. } => write!(f, "ApiToken({email}, ***)"),
        }
    }
}

impl BitbucketCredential {
    /// The single string [`Provider`] calls take: the OAuth token, or
    /// `email:token` for an API token (OAuth tokens never contain `:`).
    #[must_use]
    pub fn encode(&self) -> String {
        match self {
            Self::OAuth(token) => token.clone(),
            Self::ApiToken { email, token } => format!("{email}:{token}"),
        }
    }

    #[must_use]
    pub fn decode(text: &str) -> Self {
        match text.split_once(':') {
            Some((email, token)) => Self::ApiToken {
                email: email.to_owned(),
                token: token.to_owned(),
            },
            None => Self::OAuth(text.to_owned()),
        }
    }

    /// The user name Git sends over HTTPS.
    #[must_use]
    pub fn git_username(&self, account: &Account) -> String {
        match self {
            Self::OAuth(_) => "x-token-auth".to_owned(),
            Self::ApiToken { .. } => account.username.clone(),
        }
    }

    /// The password Git sends over HTTPS.
    #[must_use]
    pub fn git_password(&self) -> &str {
        match self {
            Self::OAuth(token) | Self::ApiToken { token, .. } => token,
        }
    }

    fn authorization(&self) -> String {
        match self {
            Self::OAuth(token) => format!("Bearer {token}"),
            Self::ApiToken { email, token } => {
                format!("Basic {}", STANDARD.encode(format!("{email}:{token}")))
            }
        }
    }
}

pub struct Bitbucket<C> {
    client: C,
}

impl<C: HttpClient> Bitbucket<C> {
    pub fn new(client: C) -> Self {
        Self { client }
    }

    /// The page to open in the browser to sign in with OAuth.
    #[must_use]
    pub fn authorize_url(&self, client_id: &str, state: &str) -> String {
        format!(
            "https://{HOST}/site/oauth2/authorize?client_id={}&response_type=code&state={}",
            percent_encode(client_id),
            percent_encode(state)
        )
    }

    /// Exchanges the redirect's code for tokens. Bitbucket's OAuth
    /// consumers authenticate with their secret.
    pub async fn exchange_code(&self, client_id: &str, secret: &str, code: &str) -> Result<Tokens> {
        self.token(
            client_id,
            secret,
            &[("grant_type", "authorization_code"), ("code", code)],
        )
        .await
    }

    pub async fn refresh(&self, client_id: &str, secret: &str, refresh: &str) -> Result<Tokens> {
        self.token(
            client_id,
            secret,
            &[("grant_type", "refresh_token"), ("refresh_token", refresh)],
        )
        .await
    }

    async fn token(
        &self,
        client_id: &str,
        secret: &str,
        fields: &[(&str, &str)],
    ) -> Result<Tokens> {
        let request = Request::post(
            format!("https://{HOST}/site/oauth2/access_token"),
            form_encode(fields),
        )
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header(
            "Authorization",
            format!("Basic {}", STANDARD.encode(format!("{client_id}:{secret}"))),
        );
        let response = self.send(request, None).await?;
        parse(&response.body)
    }

    async fn send(&self, request: Request, token: Option<&str>) -> Result<Response> {
        let mut request = request
            .header("Accept", "application/json")
            .header("User-Agent", "Bonsai");
        if let Some(token) = token {
            request = request.header(
                "Authorization",
                BitbucketCredential::decode(token).authorization(),
            );
        }
        let response = self
            .client
            .send(request)
            .await
            .map_err(|message| Error::Network {
                host: HOST.to_owned(),
                message,
            })?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(error(&response))
        }
    }

    /// Workspaces the account can reach, by slug, the first 100. Bitbucket
    /// says whether a repository can be made in one only when asked to.
    pub async fn workspaces(&self, token: &str) -> Result<Vec<String>> {
        let response = self
            .send(
                Request::get(format!("{API}/user/workspaces?pagelen=100")),
                Some(token),
            )
            .await?;
        let page: Values<WorkspaceAccess> = parse(&response.body)?;
        Ok(page.values.into_iter().map(|a| a.workspace.slug).collect())
    }

    /// Repositories the account is a member of across its workspaces.
    /// Bitbucket retired `GET /repositories`, which listed them all at once
    /// (CHANGE-2770), so this asks each workspace for a page and shows
    /// those together, newest change first. The cursor is the pages still
    /// to read, one URL a line: a workspace's next page takes its turn
    /// after the workspaces not yet asked.
    async fn list(&self, token: &str, query: &RepositoryQuery) -> Result<Page<RemoteRepository>> {
        let mut urls: VecDeque<String> = if let Some(cursor) = &query.cursor {
            decode_cursor(cursor)?
        } else {
            let search = query.search.trim();
            self.workspaces(token)
                .await?
                .iter()
                .map(|workspace| first_repositories_url(workspace, search))
                .collect()
        };
        let mut repos: Vec<Repo> = Vec::new();
        // Goes on past pages with nothing to show, so a search isn't left
        // looking empty while workspaces remain.
        while repos.is_empty() && !urls.is_empty() {
            let now: Vec<String> = urls.drain(..urls.len().min(MAX_WORKSPACES)).collect();
            let pages: Vec<(String, Result<Values<Repo>>)> = stream::iter(now)
                .map(|url| async move {
                    let page = self
                        .send(Request::get(url.clone()), Some(token))
                        .await
                        .and_then(|response| parse(&response.body));
                    (url, page)
                })
                .buffered(WORKSPACES_AT_ONCE)
                .collect()
                .await;
            let mut answered = false;
            let mut failed = None;
            for (url, page) in pages {
                match page {
                    Ok(page) => {
                        answered = true;
                        repos.extend(page.values);
                        urls.extend(page.next.filter(|next| is_api_url(next)));
                    }
                    // A workspace that refuses, say for wanting single
                    // sign-on, doesn't hide the others' repositories. One
                    // that couldn't be reached is asked again next time.
                    Err(error) => {
                        if matches!(
                            error,
                            Error::Network { .. } | Error::RateLimited(..) | Error::Status { .. }
                        ) {
                            urls.push_back(url);
                        }
                        failed.get_or_insert(error);
                    }
                }
            }
            if let (false, Some(error)) = (answered, failed) {
                return Err(error);
            }
        }
        // RFC 3339 in UTC sorts as text; the sort keeps a workspace's own
        // order on a tie.
        repos.sort_by(|a, b| b.updated_on.cmp(&a.updated_on));
        Ok(Page {
            items: repos.into_iter().map(Repo::into_remote).collect(),
            next: (!urls.is_empty()).then(|| Vec::from(urls).join("\n")),
        })
    }
}

fn first_repositories_url(workspace: &str, search: &str) -> String {
    let mut url = format!(
        "{API}/repositories/{}?role=member&sort=-updated_on&pagelen={PER_PAGE}",
        percent_encode(workspace)
    );
    if !search.is_empty() {
        let escaped = search.replace('\\', "\\\\").replace('"', "\\\"");
        url.push_str("&q=");
        url.push_str(&percent_encode(&format!(
            "name ~ \"{escaped}\" OR description ~ \"{escaped}\""
        )));
    }
    url
}

/// Whether a URL is Bitbucket's API, which is all the token may go to.
fn is_api_url(url: &str) -> bool {
    url.starts_with(&format!("{API}/"))
}

/// Reads a cursor from [`Bitbucket::list`]: every line must be a
/// Bitbucket API URL, since the token goes along with it.
fn decode_cursor(cursor: &str) -> Result<VecDeque<String>> {
    if cursor.is_empty() || !cursor.lines().all(is_api_url) {
        return Err(Error::Rejected(
            "That page link is not from Bitbucket.".to_owned(),
        ));
    }
    Ok(cursor.lines().map(str::to_owned).collect())
}

/// The scopes Bitbucket says a refused request needs, from
/// `{"error": {"message": "Your credentials lack one or more required
/// privilege scopes.", "detail": {"required": [...], "granted": [...]}}}`.
fn required_scopes(body: &[u8]) -> Option<Vec<String>> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let scopes: Vec<String> = body
        .get("error")?
        .get("detail")?
        .get("required")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    (!scopes.is_empty()).then_some(scopes)
}

fn error(response: &Response) -> Error {
    let message = serde_json::from_slice::<Value>(&response.body)
        .ok()
        .and_then(|body| {
            let error = body.get("error")?;
            let message = error.get("message")?.as_str()?.to_owned();
            // Field errors arrive as {"fields": {"name": ["..."]}}.
            let fields = error
                .get("fields")
                .and_then(Value::as_object)
                .map_or_default(|fields| {
                    fields
                        .iter()
                        .flat_map(|(_, problems)| {
                            problems
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                        })
                        .collect::<Vec<_>>()
                });
            Some(if fields.is_empty() {
                message
            } else {
                format!("{message}: {}", fields.join(", "))
            })
        });
    match response.status {
        401 => Error::Unauthorized(HOST.to_owned()),
        429 => Error::RateLimited(
            "Bitbucket".to_owned(),
            crate::http::retry_at(response, None, crate::token::now()),
        ),
        404 => Error::NotFound,
        403 if required_scopes(&response.body).is_some() => Error::MissingScope {
            host: HOST.to_owned(),
            scopes: required_scopes(&response.body).unwrap_or_default(),
        },
        400 | 403 | 409 => message.map_or(
            Error::Status {
                host: HOST.to_owned(),
                status: response.status,
            },
            Error::Rejected,
        ),
        status => Error::Status {
            host: HOST.to_owned(),
            status,
        },
    }
}

impl<C: HttpClient> Bitbucket<C> {
    /// Every comment on a pull request or issue, oldest first, from
    /// `url` and the pages after it: up to [`COMMENT_PAGES`] of them, and
    /// only while they stay on Bitbucket's API, since the token goes
    /// along. One list holds the conversation's comments and the diff's,
    /// so the first page alone can miss all of either. A page with
    /// nothing on it, or one whose `next` is a page already read, is the
    /// last: a host that sends the same page over isn't read again.
    async fn every_comment(&self, token: &str, url: String) -> Result<Vec<CommentBody>> {
        let mut comments = Vec::new();
        let mut read = std::collections::HashSet::new();
        let mut url = Some(url);
        while let Some(this) = url.take() {
            if read.len() == COMMENT_PAGES {
                break;
            }
            let response = self.send(Request::get(this.clone()), Some(token)).await?;
            read.insert(this);
            let page: Values<CommentBody> = parse(&response.body)?;
            if page.values.is_empty() {
                break;
            }
            comments.extend(page.values);
            url = page
                .next
                .filter(|next| is_api_url(next) && !read.contains(next));
        }
        Ok(comments)
    }

    /// A list from `first`, a page after another by each one's `next`
    /// until there are `most` of them, whether the list goes on past
    /// what was read, and why when that is for a page that wasn't
    /// answered (see [`crate::http::later_page_unread`]).
    ///
    /// A `next` is followed on Bitbucket's API only, so the token never
    /// goes to another host: one that names another address is asked for
    /// here, as the page after this one. A page with nothing on it is
    /// the last; so is one whose `next` is a page already read, or that
    /// holds what an earlier page did.
    async fn every_page<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        first: String,
        most: usize,
    ) -> Result<(Vec<T>, bool, Option<String>)> {
        let mut items = Vec::new();
        let mut read = crate::http::PagesRead::default();
        let mut pages = 0;
        let mut url = Some(first.clone());
        while let Some(this) = url.take() {
            if !read.asks(&this) {
                return Ok((items, true, None));
            }
            let response = match self.send(Request::get(this), Some(token)).await {
                Ok(response) => response,
                // The pages before one that wasn't answered stay.
                Err(error) => {
                    let why = crate::http::later_page_unread(error, pages > 0)?;
                    return Ok((items, true, Some(why)));
                }
            };
            if !read.answers(&response.body) {
                return Ok((items, true, None));
            }
            let page: Values<T> = parse(&response.body)?;
            pages += 1;
            if page.values.is_empty() {
                break;
            }
            items.extend(page.values);
            url = page.next.map(|next| {
                if is_api_url(&next) {
                    next
                } else {
                    crate::http::numbered_page(&first, pages + 1)
                }
            });
            if items.len() >= most {
                break;
            }
        }
        Ok((items, url.is_some(), None))
    }

    /// The members of the repository's workspace, from at most `pages`
    /// pages of 100.
    async fn members(
        &self,
        token: &str,
        full_name: &str,
        pages: usize,
    ) -> Result<Vec<Participant>> {
        let (workspace, _) = full_name.split_once('/').ok_or(Error::NotFound)?;
        let mut url = format!(
            "{API}/workspaces/{}/members?pagelen=100",
            percent_encode(workspace)
        );
        let mut members = Vec::new();
        for _ in 0..pages {
            let response = self.send(Request::get(url), Some(token)).await?;
            let page: Values<Membership> = parse(&response.body)?;
            members.extend(page.values.into_iter().map(|m| m.user));
            match page.next {
                Some(next) if next.starts_with(&format!("{API}/")) => url = next,
                _ => break,
            }
        }
        Ok(members)
    }

    /// Changes a pull request. Bitbucket's PUT takes the whole pull
    /// request and can reset what the body leaves out, its reviewers
    /// above all, so this reads the pull request and sends back what it
    /// has, with whatever `change` sets on top.
    async fn update_pull(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        change: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<()>,
    ) -> Result<()> {
        let url = format!("{}/pullrequests/{number}", repo_url(full_name)?);
        // Only a pull request's own URL lists its reviewers.
        let response = self.send(Request::get(url.clone()), Some(token)).await?;
        let current: Value = parse(&response.body)?;
        let mut fields = serde_json::Map::new();
        for key in ["title", "description", "draft", "close_source_branch"] {
            if let Some(value) = current.get(key).filter(|v| !v.is_null()) {
                fields.insert(key.to_owned(), value.clone());
            }
        }
        if let Some(branch) = current.pointer("/destination/branch/name") {
            fields.insert(
                "destination".to_owned(),
                json!({ "branch": { "name": branch } }),
            );
        }
        if let Some(reviewers) = current.get("reviewers").and_then(Value::as_array) {
            let reviewers: Vec<Value> = reviewers
                .iter()
                .filter_map(|r| r.get("uuid").filter(|u| u.is_string()))
                .map(|uuid| json!({ "uuid": uuid }))
                .collect();
            fields.insert("reviewers".to_owned(), Value::Array(reviewers));
        }
        change(&mut fields)?;
        self.send(
            Request::put(url, Value::Object(fields).to_string())
                .header("Content-Type", "application/json"),
            Some(token),
        )
        .await?;
        Ok(())
    }

    /// Pull request `number`'s reviewers and participants, which only its
    /// own URL lists.
    async fn pull_reviewers(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<PullReviewers> {
        let url = format!("{}/pullrequests/{number}", repo_url(full_name)?);
        let response = self.send(Request::get(url), Some(token)).await?;
        parse(&response.body)
    }

    /// The pipeline with this build number, from the latest 100: steps and
    /// stopping take its UUID.
    async fn pipeline(&self, token: &str, full_name: &str, number: u64) -> Result<Pipeline> {
        self.latest_pipelines(token, full_name)
            .await?
            .into_iter()
            .find(|p| p.build_number == number)
            .ok_or(Error::NotFound)
    }

    /// The latest 100 pipelines, newest first.
    async fn latest_pipelines(&self, token: &str, full_name: &str) -> Result<Vec<Pipeline>> {
        let url = format!(
            "{}/pipelines/?sort=-created_on&pagelen=100",
            repo_url(full_name)?
        );
        let response = self.send(Request::get(url), Some(token)).await?;
        let page: Values<Pipeline> = parse(&response.body)?;
        Ok(page.values)
    }

    /// Starts `pipeline` again: the same pipeline on the same commit,
    /// since Bitbucket can't run only some steps again from the API.
    async fn start_again(&self, token: &str, full_name: &str, pipeline: &Pipeline) -> Result<()> {
        self.send(
            Request::post(
                format!("{}/pipelines/", repo_url(full_name)?),
                json!({ "target": pipeline.target }).to_string(),
            )
            .header("Content-Type", "application/json"),
            Some(token),
        )
        .await?;
        Ok(())
    }

    /// Starts the failed pipelines among commit `sha`'s checks again,
    /// those that are `whose`: each is looked up first, and only one
    /// that ran on that very commit, for `whose`, and that nobody
    /// started by hand is started. A status only says a number; this
    /// makes sure of what that number is before running it.
    async fn rerun_failed_pipelines(
        &self,
        token: &str,
        full_name: &str,
        sha: &str,
        number: Option<u64>,
    ) -> Result<usize> {
        let checks = self.checks(token, full_name, sha).await?;
        let failed = crate::types::failed_runs(&checks);
        let whose = if number.is_some() {
            " of this pull request"
        } else {
            ""
        };
        if failed.is_empty() {
            return Err(crate::types::no_failed_runs(self, whose));
        }
        let source = match number {
            Some(number) => {
                let url = format!("{}/pullrequests/{number}", repo_url(full_name)?);
                let response = self.send(Request::get(url), Some(token)).await?;
                let pull: PullSource = parse(&response.body)?;
                pull.source.branch.map_or_default(|branch| branch.name)
            }
            None => String::new(),
        };
        let of = match number {
            Some(number) => PipelinesOf::Pull {
                number,
                source: &source,
            },
            None => PipelinesOf::Commit,
        };
        let pipelines = self.latest_pipelines(token, full_name).await?;
        let again: Vec<&Pipeline> = failed
            .iter()
            .filter_map(|number| pipelines.iter().find(|p| p.build_number == *number))
            .filter(|p| p.is_of_commit(sha) && p.is_for(&of) && !p.by_hand())
            .collect();
        if again.is_empty() {
            return Err(crate::types::no_failed_runs(self, whose));
        }
        let mut results = Vec::with_capacity(again.len());
        for pipeline in again {
            results.push(self.start_again(token, full_name, pipeline).await);
        }
        crate::types::started_of(results)
    }
}

/// The build number of the pipeline a build status links to, when it is
/// one of Bitbucket Pipelines' in repository `full_name`:
/// `…/{full_name}/addon/pipelines/home#!/results/42`, or
/// `…/{full_name}/pipelines/results/42`. Another service's status has
/// none, and neither has a link to another repository's pipeline, whose
/// number would name some other pipeline here.
fn pipeline_number(url: &str, full_name: &str) -> Option<u64> {
    let rest = url
        .strip_prefix("https://")?
        .strip_prefix(HOST)?
        .strip_prefix('/')?;
    // Workspaces and repositories are named the same in any case.
    let repository = rest.get(..full_name.len())?;
    if !repository.eq_ignore_ascii_case(full_name) {
        return None;
    }
    let rest = rest[full_name.len()..].strip_prefix('/')?;
    let number = rest
        .strip_prefix("pipelines/results/")
        .or_else(|| rest.strip_prefix("addon/pipelines/home#!/results/"))?;
    number.split(['/', '?', '#']).next()?.parse().ok()
}

/// Whose failed pipelines are started again.
enum PipelinesOf<'a> {
    /// A commit's.
    Commit,
    /// A pull request's: the ones made for it, or for its source branch.
    Pull { number: u64, source: &'a str },
}

/// A pipeline's or step's state: `PENDING`, `IN_PROGRESS`, or `COMPLETED`
/// with a result.
fn pipeline_state(state: &PipelineStateBody) -> CheckState {
    match (
        state.name.as_str(),
        state.result.as_ref().map(|r| r.name.as_str()),
    ) {
        ("COMPLETED", Some("SUCCESSFUL")) => CheckState::Success,
        ("COMPLETED", Some("FAILED" | "ERROR")) => CheckState::Failure,
        ("COMPLETED", _) => CheckState::Skipped,
        _ => CheckState::Pending,
    }
}

#[derive(Deserialize)]
struct UserId {
    uuid: String,
}

#[derive(Deserialize)]
struct PipelineStateBody {
    name: String,
    result: Option<PipelineResult>,
}

#[derive(Deserialize)]
struct PipelineResult {
    name: String,
}

#[derive(Deserialize)]
struct Pipeline {
    uuid: String,
    build_number: u64,
    #[serde(default)]
    created_on: String,
    state: PipelineStateBody,
    /// Kept whole to start the same pipeline again.
    #[serde(default)]
    target: Value,
    trigger: Option<PipelineTrigger>,
    creator: Option<PipelineCreator>,
}

#[derive(Deserialize)]
struct PipelineTrigger {
    #[serde(default)]
    name: String,
    /// `pipeline_trigger_push`, `pipeline_trigger_manual`, …
    #[serde(rename = "type", default)]
    kind: String,
}

/// The branch a pull request comes from.
#[derive(Deserialize)]
struct PullSource {
    source: PullSourceEnd,
}

#[derive(Deserialize)]
struct PullSourceEnd {
    branch: Option<BranchName>,
}

#[derive(Deserialize)]
struct BranchName {
    name: String,
}

#[derive(Deserialize)]
struct PipelineCreator {
    nickname: Option<String>,
    display_name: Option<String>,
}

impl Pipeline {
    fn target_text(&self, pointer: &str) -> &str {
        self.target
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// Whether somebody started it by hand, or it is a custom pipeline,
    /// which only runs when asked for: starting one again would do
    /// again whatever that person meant to do once (a deployment, say),
    /// without the variables they gave it.
    fn by_hand(&self) -> bool {
        self.target_text("/selector/type") == "custom"
            || self.trigger.as_ref().is_some_and(|trigger| {
                trigger.kind == "pipeline_trigger_manual"
                    || trigger.name.eq_ignore_ascii_case("manual")
            })
    }

    /// Whether it ran on commit `sha`, which may be cut short.
    fn is_of_commit(&self, sha: &str) -> bool {
        let hash = self.target_text("/commit/hash");
        !hash.is_empty() && !sha.is_empty() && (hash.starts_with(sha) || sha.starts_with(hash))
    }

    /// Whether it was made for `whose`: any pipeline is a commit's; a
    /// pull request's are the ones for that pull request, and the ones
    /// for the branch it comes from.
    fn is_for(&self, whose: &PipelinesOf<'_>) -> bool {
        match whose {
            PipelinesOf::Commit => true,
            PipelinesOf::Pull { number, source } => match self.target_text("/type") {
                "pipeline_pullrequest_target" => {
                    self.target
                        .pointer("/pullrequest/id")
                        .and_then(Value::as_u64)
                        == Some(*number)
                }
                "pipeline_ref_target" => {
                    self.target_text("/ref_type") == "branch"
                        && !source.is_empty()
                        && self.target_text("/ref_name") == *source
                }
                _ => false,
            },
        }
    }

    fn into_run(self, full_name: &str) -> CiRun {
        let text = |pointer: &str| {
            self.target
                .pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let branch = match text("/ref_name") {
            name if name.is_empty() => text("/source"),
            name => name,
        };
        let pattern = text("/selector/pattern");
        CiRun {
            awaiting_approval: false,
            id: self.build_number,
            state: pipeline_state(&self.state),
            name: if pattern.is_empty() {
                "Pipeline".to_owned()
            } else {
                format!("Pipeline: {pattern}")
            },
            title: format!("Pipeline #{}", self.build_number),
            branch,
            sha: text("/commit/hash"),
            event: self.trigger.map_or_default(|t| t.name.to_ascii_lowercase()),
            created_at: self.created_on,
            url: format!(
                "https://{HOST}/{full_name}/pipelines/results/{}",
                self.build_number
            ),
            actor: self.creator.and_then(|c| c.nickname.or(c.display_name)),
        }
    }
}

#[derive(Deserialize)]
struct PipelineStep {
    uuid: String,
    name: Option<String>,
    state: PipelineStateBody,
}

fn parse<'de, T: Deserialize<'de>>(body: &'de [u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|error| Error::Parse {
        host: HOST.to_owned(),
        message: error.to_string(),
    })
}

impl<C: HttpClient> Provider for Bitbucket<C> {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Bitbucket
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            create: true,
            create_in_organization: true,
            labels: false,
        }
    }

    fn current_user<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Account>> {
        Box::pin(async move {
            let response = self
                .send(Request::get(format!("{API}/user")), Some(token))
                .await?;
            let user: User = parse(&response.body)?;
            Ok(Account {
                kind: ProviderKind::Bitbucket,
                host: HOST.to_owned(),
                api_url: API.to_owned(),
                username: user.username,
                display_name: user.display_name.filter(|n| !n.is_empty()),
                avatar_url: user.links.and_then(|l| l.avatar).map(|a| a.href),
            })
        })
    }

    /// Bitbucket lists the credential's scopes in `X-OAuth-Scopes` and its
    /// kind in `X-Credential-Type`; it reports no expiry.
    fn token_info<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<TokenInfo>> {
        Box::pin(async move {
            let response = self
                .send(Request::get(format!("{API}/user")), Some(token))
                .await?;
            let api_token = matches!(
                BitbucketCredential::decode(token),
                BitbucketCredential::ApiToken { .. }
            );
            let kind = if api_token {
                TokenKind::ApiToken
            } else if response
                .header("x-credential-type")
                .is_some_and(|kind| kind.ends_with("access_token"))
            {
                TokenKind::AccessToken
            } else {
                TokenKind::OAuth
            };
            let scopes = response
                .header("x-oauth-scopes")
                .map(crate::token::scope_list);
            Ok(TokenInfo {
                kind,
                shortfalls: scopes
                    .as_deref()
                    .map_or_default(|scopes| crate::token::bitbucket_shortfalls(scopes, api_token)),
                note: scopes
                    .is_none()
                    .then(|| "Bitbucket didn't report this token's scopes.".to_owned()),
                scopes,
                expiry: Expiry::Unknown,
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
            let (workspace, slug) = full_name.split_once('/').ok_or(Error::NotFound)?;
            let response = self
                .send(
                    Request::get(format!(
                        "{API}/repositories/{}/{}",
                        percent_encode(workspace),
                        percent_encode(slug)
                    )),
                    Some(token),
                )
                .await?;
            Ok(parse::<Repo>(&response.body)?.into_remote())
        })
    }

    /// Creates the repository in `new.owner`, or in the workspace named
    /// after the account when there is none.
    fn create_repository<'a>(
        &'a self,
        token: &'a str,
        new: &'a NewRepository,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let workspace = match &new.owner {
                Some(workspace) => workspace.clone(),
                None => self.current_user(token).await?.username,
            };
            let slug = slug(&new.name);
            let body = json!({
                "scm": "git",
                "name": new.name,
                "description": new.description.clone().unwrap_or_default(),
                "is_private": new.private,
            });
            let response = self
                .send(
                    Request::post(
                        format!(
                            "{API}/repositories/{}/{}",
                            percent_encode(&workspace),
                            percent_encode(&slug)
                        ),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(parse::<Repo>(&response.body)?.into_remote())
        })
    }

    /// The username, which Git pairs with an API token. OAuth sign-ins use
    /// [`BitbucketCredential::git_username`] instead.
    fn git_username(&self, account: &Account) -> String {
        account.username.clone()
    }

    fn fork_named(&self, fork: &str) -> Option<crate::ForkHead> {
        // A workspace and a repository's slug, of the characters
        // Bitbucket allows in them: what's made of it is handed to Git.
        let (workspace, slug) = fork.split_once('/')?;
        let plain = |part: &str| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        (plain(workspace) && plain(slug)).then(|| crate::ForkHead {
            owner: workspace.to_owned(),
            https_url: format!("https://{HOST}/{workspace}/{slug}.git"),
            ssh_url: Some(format!("git@{HOST}:{workspace}/{slug}.git")),
            maintainers_can_push: None,
        })
    }

    fn pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            let url = format!("{}/pullrequests/{number}", repo_url(full_name)?);
            let response = self.send(Request::get(url), Some(token)).await?;
            Ok(parse::<Pull>(&response.body)?.into_pull_request(full_name))
        })
    }

    fn pull_requests<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        query: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<PullRequest>>> {
        Box::pin(async move {
            let states: &[&str] = match query.state {
                StateFilter::Open => &["OPEN"],
                StateFilter::Closed => &["MERGED", "DECLINED", "SUPERSEDED"],
                StateFilter::All => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
            };
            let mut first = format!(
                "{}/pullrequests?pagelen={PER_PAGE}&sort=-updated_on",
                repo_url(full_name)?
            );
            for state in states {
                first.push_str("&state=");
                first.push_str(state);
            }
            if let Some(search) = &query.search {
                // Bitbucket's pull requests have no labels or milestones,
                // so nothing matches a search for them.
                let Some(q) = crate::search::bbql_query(search) else {
                    return Ok(Page {
                        items: Vec::new(),
                        next: None,
                    });
                };
                if !q.is_empty() {
                    // The states go in the query too: a `q` stands in
                    // for the default state, so it can't be left to
                    // the `state` parameters alone.
                    let states = states
                        .iter()
                        .map(|state| format!("state = \"{state}\""))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    first.push_str("&q=");
                    first.push_str(&percent_encode(&format!("({states}) AND {q}")));
                }
            }
            let url = page_url(first, query.cursor.as_ref())?;
            let response = self.send(Request::get(url), Some(token)).await?;
            let page: Values<Pull> = parse(&response.body)?;
            Ok(Page {
                items: page
                    .values
                    .into_iter()
                    .map(|pull| pull.into_pull_request(full_name))
                    .collect(),
                next: page.next,
            })
        })
    }

    fn searches_items(&self, kind: ItemKind) -> bool {
        kind == ItemKind::PullRequest
    }

    /// Bitbucket Cloud took its issue tracker and the API for it away
    /// (CHANGE-3071), so no repository has one.
    fn issues<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a ItemQuery,
    ) -> BoxFuture<'a, Result<Page<Issue>>> {
        Box::pin(async { Err(Error::NotFound) })
    }

    fn create_pull_request<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        new: &'a NewPullRequest,
    ) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            let source = match &new.head_repo {
                Some(fork) => json!({
                    "branch": { "name": new.head },
                    "repository": { "full_name": fork },
                }),
                None => json!({ "branch": { "name": new.head } }),
            };
            let body = json!({
                "title": new.title,
                "description": new.body,
                "source": source,
                "destination": { "branch": { "name": new.base } },
                "draft": new.draft,
            });
            let response = self
                .send(
                    Request::post(
                        format!("{}/pullrequests", repo_url(full_name)?),
                        body.to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(parse::<Pull>(&response.body)?.into_pull_request(full_name))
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
            let url = format!(
                "{}/{}/{number}/comments?pagelen=100&sort=created_on",
                repo_url(full_name)?,
                item_path(kind)?
            );
            Ok(split_comments(self.every_comment(token, url).await?).0)
        })
    }

    /// What happened to a pull request, from its activity log: approvals,
    /// change requests, and what its `update` entries show changed.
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
            let mut url = format!(
                "{}/pullrequests/{number}/activity?pagelen=50",
                repo_url(full_name)?
            );
            let mut activity = Vec::new();
            // Whether the last page read was the log's last.
            let mut complete = false;
            // Newest first, so a long log keeps its latest entries.
            for _ in 0..ACTIVITY_PAGES {
                let response = self.send(Request::get(url), Some(token)).await?;
                let page: Values<Activity> = parse(&response.body)?;
                activity.extend(page.values);
                match page.next {
                    Some(next) if is_api_url(&next) => url = next,
                    Some(_) => break,
                    None => {
                        complete = true;
                        break;
                    }
                }
            }
            Ok(activity_events(activity, complete))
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
            let url = format!("{}/pullrequests/{number}", repo_url(full_name)?);
            // Bitbucket's merge takes no head commit, so it is checked
            // first. Bitbucket gives a short hash.
            if let Some(expected) = &options.expected_head {
                let response = self.send(Request::get(url.clone()), Some(token)).await?;
                let current: Value = parse(&response.body)?;
                if let Some(hash) = current
                    .pointer("/source/commit/hash")
                    .and_then(Value::as_str)
                    .filter(|h| !h.is_empty())
                    && !(expected.starts_with(hash) || hash.starts_with(expected.as_str()))
                {
                    return Err(Error::HeadMoved);
                }
            }
            let strategy = match options.method {
                MergeMethod::Merge => "merge_commit",
                MergeMethod::Squash => "squash",
                MergeMethod::Rebase => "fast_forward",
            };
            let mut body = json!({ "type": "pullrequest", "merge_strategy": strategy });
            if options.writes_commit()
                && let Some(message) = options.full_message()
            {
                body["message"] = json!(message);
            }
            // Left out, the pull request's own "Close source branch"
            // (`close_source_branch`) decides.
            if let Some(delete) = options.delete_branch {
                body["close_source_branch"] = json!(delete);
            }
            self.send(
                Request::post(format!("{url}/merge"), body.to_string())
                    .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(None)
        })
    }

    /// The pull request's "Close source branch after the pull request is
    /// merged" (`close_source_branch`), which its author ticks or the
    /// repository's default sets.
    fn deletes_branch_on_merge<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async move {
            let url = format!("{}/pullrequests/{number}", repo_url(full_name)?);
            let response = self.send(Request::get(url), Some(token)).await?;
            let pull: Value = parse(&response.body)?;
            Ok(Some(
                pull.get("close_source_branch")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ))
        })
    }

    fn create_issue<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a NewIssue,
    ) -> BoxFuture<'a, Result<Issue>> {
        Box::pin(async { Err(no_issues()) })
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
            let action = match verdict {
                Verdict::Approve => "approve",
                Verdict::RequestChanges => "request-changes",
            };
            self.send(
                Request::post(
                    format!("{}/pullrequests/{number}/{action}", repo_url(full_name)?),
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
                "{}/pullrequests/{number}/comments?pagelen=100&sort=created_on",
                repo_url(full_name)?
            );
            Ok(split_comments(self.every_comment(token, url).await?).1)
        })
    }

    fn comments_with_line_comments<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> Option<BoxFuture<'a, Result<Discussion>>> {
        Some(Box::pin(async move {
            let url = format!(
                "{}/pullrequests/{number}/comments?pagelen=100&sort=created_on",
                repo_url(full_name)?
            );
            Ok(split_comments(self.every_comment(token, url).await?))
        }))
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
            let parent: u64 = thread.parse().map_err(|_| Error::NotFound)?;
            let response = self
                .send(
                    Request::post(
                        format!("{}/pullrequests/{number}/comments", repo_url(full_name)?),
                        json!({ "content": { "raw": body }, "parent": { "id": parent } })
                            .to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(parse::<CommentBody>(&response.body)?.into_comment())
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
            let inline = inline_place(target)?;
            let response = self
                .send(
                    Request::post(
                        format!("{}/pullrequests/{number}/comments", repo_url(full_name)?),
                        json!({ "content": { "raw": body }, "inline": inline }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            let comment: CommentBody = parse(&response.body)?;
            // Where Bitbucket says it put the comment; where it was sent,
            // when the answer leaves that out.
            let (start_line, old_start_line) = match &comment.inline {
                Some(placed) => placed.start(),
                None => (
                    inline["start_to"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok()),
                    inline["start_from"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok()),
                ),
            };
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
                thread: comment.id.to_string(),
                resolved: false,
                comment: comment.into_comment(),
            })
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
            let url = format!(
                "{}/pullrequests/{number}/comments/{id}/resolve",
                repo_url(full_name)?
            );
            let request = if resolved {
                Request::post(url, "{}").header("Content-Type", "application/json")
            } else {
                Request::delete(url)
            };
            self.send(request, Some(token)).await?;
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
            let url = format!(
                "{}/pullrequests/{number}/diffstat?pagelen=100",
                repo_url(full_name)?
            );
            // 100 a page, every page up to the most that are read.
            let (mut stats, more, unread) = self
                .every_page::<DiffStat>(token, url, crate::MOST_CHANGED_FILES)
                .await?;
            let more = more || stats.len() > crate::MOST_CHANGED_FILES;
            stats.truncate(crate::MOST_CHANGED_FILES);
            // The hunks come from the unified diff, which redirects to the
            // spec's diff. Without it the list still shows: Bitbucket
            // answers 555 for a diff too large to make. A host that
            // couldn't be reached fails the read, rather than every file
            // showing as one with no changes to read.
            let diff_url = format!("{}/pullrequests/{number}/diff", repo_url(full_name)?);
            let mut lines_unread = None;
            let mut hunks_by_path = match self.send(Request::get(diff_url), Some(token)).await {
                Ok(diff) => split_diff(&String::from_utf8_lossy(&diff.body)),
                Err(Error::Status { status: 555, .. }) => Vec::new(),
                // A list already cut short by a page that wasn't
                // answered shows what was read of it, and says why its
                // files have no lines.
                Err(error) if error.is_no_answer() => {
                    lines_unread = Some(crate::http::later_page_unread(error, unread.is_some())?);
                    Vec::new()
                }
                Err(_) => Vec::new(),
            };
            let files = stats
                .into_iter()
                .filter_map(|stat| {
                    let old = stat.old.map(|p| p.path);
                    let new = stat.new.map(|p| p.path);
                    let change = match stat.status.as_str() {
                        "added" => FileChange::Added,
                        "removed" => FileChange::Removed,
                        "renamed" => FileChange::Renamed,
                        _ => FileChange::Modified,
                    };
                    let path = new.clone().or_else(|| old.clone())?;
                    let hunks = hunks_by_path
                        .iter()
                        .position(|(p, _)| *p == path)
                        .map(|i| hunks_by_path.swap_remove(i).1);
                    Some(ChangedFile {
                        path,
                        old_path: (change == FileChange::Renamed).then_some(old).flatten(),
                        change,
                        additions: stat.lines_added,
                        deletions: stat.lines_removed,
                        patch: hunks,
                    })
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

    fn can_comment_on_line_ranges(&self) -> bool {
        true
    }

    fn can_add_ssh_key(&self) -> bool {
        true
    }

    /// Bitbucket verifies no commit signatures, so a key is only for
    /// signing in either way.
    fn add_ssh_key<'a>(
        &'a self,
        token: &'a str,
        title: &'a str,
        key: &'a str,
        _usage: KeyUse,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let response = self
                .send(Request::get(format!("{API}/user")), Some(token))
                .await?;
            let user: UserId = parse(&response.body)?;
            self.send(
                Request::post(
                    format!("{API}/users/{}/ssh-keys", percent_encode(&user.uuid)),
                    json!({ "key": key, "label": title }).to_string(),
                )
                .header("Content-Type", "application/json"),
                Some(token),
            )
            .await?;
            Ok(())
        })
    }

    fn has_issues(&self) -> bool {
        false
    }

    fn can_list_runs(&self) -> bool {
        true
    }

    /// Pipelines, by build number.
    fn ci_runs<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<CiRun>>> {
        Box::pin(async move {
            let mut url = format!(
                "{}/pipelines/?sort=-created_on&pagelen=30",
                repo_url(full_name)?
            );
            if let Some(branch) = branch {
                url = format!("{url}&target.ref_name={}", percent_encode(branch));
            }
            let response = self.send(Request::get(url), Some(token)).await?;
            let page: Values<Pipeline> = parse(&response.body)?;
            Ok(page
                .values
                .into_iter()
                .map(|pipeline| pipeline.into_run(full_name))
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
            let pipeline = self.pipeline(token, full_name, id).await?;
            let url = format!(
                "{}/pipelines/{}/steps/?pagelen=100",
                repo_url(full_name)?,
                percent_encode(&pipeline.uuid)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let steps: Values<PipelineStep> = parse(&response.body)?;
            Ok(steps
                .values
                .into_iter()
                .map(|step| Check {
                    run: None,
                    state: pipeline_state(&step.state),
                    url: Some(format!(
                        "https://{HOST}/{full_name}/pipelines/results/{id}/steps/{}",
                        step.uuid
                    )),
                    name: step.name.unwrap_or_else(|| "Step".to_owned()),
                    job: Some(step.uuid),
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
            let pipeline = self.pipeline(token, full_name, run).await?;
            let url = format!(
                "{}/pipelines/{}/steps/{}/log",
                repo_url(full_name)?,
                percent_encode(&pipeline.uuid),
                percent_encode(job)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            Ok(String::from_utf8_lossy(&response.body).into_owned())
        })
    }

    /// Bitbucket can't rerun some steps of a pipeline from the API, so this
    /// starts the same pipeline again on the same commit.
    fn rerun_ci_run<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        id: u64,
        _failed_only: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let pipeline = self.pipeline(token, full_name, id).await?;
            self.start_again(token, full_name, &pipeline).await
        })
    }

    fn can_start_runs(&self) -> bool {
        true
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
                path: "bitbucket-pipelines.yml".to_owned(),
            }])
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
            let url = format!("{}/pipelines/", repo_url(full_name)?);
            let mut body = json!({
                "target": {
                    "type": "pipeline_ref_target",
                    "ref_type": "branch",
                    "ref_name": branch,
                }
            });
            // A custom pipeline is picked by name, and takes the variables
            // it declares.
            if let Some(custom) = workflow.strip_prefix(BITBUCKET_CUSTOM) {
                body["target"]["selector"] = json!({ "type": "custom", "pattern": custom });
                let variables: Vec<serde_json::Value> = inputs
                    .inputs
                    .iter()
                    .map(|(key, value)| json!({ "key": key, "value": value.as_text() }))
                    .chain(inputs.variables_as_list())
                    .collect();
                if !variables.is_empty() {
                    body["variables"] = serde_json::Value::Array(variables);
                }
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
            let pipeline = self.pipeline(token, full_name, id).await?;
            let url = format!(
                "{}/pipelines/{}/stopPipeline",
                repo_url(full_name)?,
                percent_encode(&pipeline.uuid)
            );
            self.send(Request::post(url, ""), Some(token)).await?;
            Ok(())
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
                "{}/commit/{}/pullrequests?pagelen={COMMIT_PULLS}",
                repo_url(full_name)?,
                percent_encode(sha)
            );
            let found: Values<PullId> = match self.send(Request::get(url), Some(token)).await {
                // 202: Bitbucket is still indexing the repository's pull
                // request commits, and has nothing to list yet.
                Ok(response) if response.status == 202 => return Ok(Vec::new()),
                Ok(response) => parse(&response.body)?,
                // Also what Bitbucket answers before it has indexed the
                // repository's pull request commits.
                Err(Error::NotFound) => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
            // The list names each pull request by its id, title and links
            // alone, so each is read for its state and branches.
            let mut pulls = Vec::new();
            for PullId { id } in found.values.into_iter().take(COMMIT_PULLS) {
                let url = format!("{}/pullrequests/{id}", repo_url(full_name)?);
                match self.send(Request::get(url), Some(token)).await {
                    Ok(response) => {
                        pulls.push(parse::<Pull>(&response.body)?.into_pull_request(full_name));
                    }
                    Err(Error::NotFound) => {}
                    Err(error) => return Err(error),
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
            let url = format!(
                "{}/pullrequests/{number}/commits?pagelen=100",
                repo_url(full_name)?
            );
            // Bitbucket lists the newest first, so a pull request with
            // more commits than are read keeps its latest.
            let (mut commits, more, _) = self
                .every_page::<PullRequestCommit>(token, url, MOST_COMMITS)
                .await?;
            let more = more || commits.len() > MOST_COMMITS;
            commits.truncate(MOST_COMMITS);
            let commits = commits
                .into_iter()
                .rev()
                .map(|commit| PullCommit {
                    title: crate::commit_title(&commit.message),
                    author: commit
                        .author
                        .user
                        .map_or_else(|| author_name(&commit.author.raw), |user| user.display_name),
                    created_at: commit.date,
                    web_url: commit
                        .links
                        .and_then(|links| links.html)
                        .map(|link| link.href),
                    sha: commit.hash,
                })
                .collect();
            Ok(PullCommits { commits, more })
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
                "{}/commit/{}/statuses?pagelen=100",
                repo_url(full_name)?,
                percent_encode(sha)
            );
            let response = self.send(Request::get(url), Some(token)).await?;
            let page: Values<BuildStatus> = parse(&response.body)?;
            Ok(page
                .values
                .into_iter()
                .map(|status| Check {
                    run: status
                        .url
                        .as_deref()
                        .and_then(|url| pipeline_number(url, full_name)),
                    job: None,
                    state: match status.state.as_str() {
                        "SUCCESSFUL" => CheckState::Success,
                        "FAILED" => CheckState::Failure,
                        "STOPPED" => CheckState::Skipped,
                        _ => CheckState::Pending,
                    },
                    name: status.name.unwrap_or(status.key),
                    url: status.url,
                })
                .collect())
        })
    }

    fn can_rerun_checks(&self) -> bool {
        true
    }

    /// Bitbucket starts a pipeline again whole, the steps that passed
    /// too.
    fn rerun_checks_label(&self) -> &'static str {
        "Run Failed Pipelines Again"
    }

    /// The commit's failed pipelines, started again: Bitbucket has no
    /// call for a commit's failed checks. Not a custom pipeline, nor one
    /// somebody started by hand.
    fn rerun_failed_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(self.rerun_failed_pipelines(token, full_name, sha, None))
    }

    /// The failed pipelines made for the pull request or for the branch
    /// it comes from, on its head commit: another branch's pipeline on
    /// the same commit isn't the pull request's to start.
    fn rerun_failed_pull_checks<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        sha: &'a str,
    ) -> BoxFuture<'a, Result<usize>> {
        Box::pin(self.rerun_failed_pipelines(token, full_name, sha, Some(number)))
    }

    fn can_request_reviewers(&self) -> bool {
        true
    }

    fn lists_reviewers(&self) -> bool {
        false
    }

    /// The workspace's members, by nickname: Bitbucket asks for reviewers
    /// by UUID, and [`Provider::request_reviewers`] looks them up again.
    fn reviewer_candidates<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Person>>> {
        Box::pin(async move {
            Ok(self
                .members(token, full_name, 1)
                .await?
                .into_iter()
                .map(Participant::into_person)
                .collect())
        })
    }

    /// Sets the pull request's reviewers to the ones it has plus
    /// `usernames`. Each is a member's nickname, or a `{UUID}`.
    fn request_reviewers<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewers: &'a [Reviewer],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut usernames = Vec::new();
            for reviewer in reviewers {
                match reviewer {
                    Reviewer::Person(name) => usernames.push(name.clone()),
                    Reviewer::Team { .. } => {
                        return Err(Error::Rejected(
                            "Bitbucket can't ask a group to review.".to_owned(),
                        ));
                    }
                }
            }
            let members = if usernames.iter().all(|name| name.starts_with('{')) {
                Vec::new()
            } else {
                self.members(token, full_name, MAX_MEMBER_PAGES).await?
            };
            let mut asked = Vec::new();
            for name in &usernames {
                asked.push(if name.starts_with('{') {
                    name.clone()
                } else {
                    member_uuid(&members, name)?
                });
            }
            self.update_pull(token, full_name, number, |fields| {
                let mut reviewers = match fields.remove("reviewers") {
                    Some(Value::Array(reviewers)) => reviewers,
                    _ => Vec::new(),
                };
                for uuid in asked {
                    let has = reviewers.iter().any(|r| {
                        r["uuid"]
                            .as_str()
                            .is_some_and(|u| u.eq_ignore_ascii_case(&uuid))
                    });
                    if !has {
                        reviewers.push(json!({ "uuid": uuid }));
                    }
                }
                fields.insert("reviewers".to_owned(), Value::Array(reviewers));
                Ok(())
            })
            .await
        })
    }

    /// Each reviewer, with their approval or change request from the
    /// pull request's participants.
    fn reviewer_states<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<ReviewerStatus>>>> {
        Box::pin(async move {
            let PullReviewers {
                reviewers,
                participants,
            } = self.pull_reviewers(token, full_name, number).await?;
            let verdict = |p: &ReviewParticipant| match p.state.as_deref() {
                Some("changes_requested") => Some(ReviewState::ChangesRequested),
                Some("approved") => Some(ReviewState::Approved),
                _ if p.approved => Some(ReviewState::Approved),
                _ => None,
            };
            let entry = |person: Person, state| ReviewerStatus {
                reviewer: Reviewer::Person(person.username),
                display_name: person.display_name,
                avatar_url: person.avatar_url,
                state,
                review_id: None,
            };
            let asked: Vec<Option<String>> = reviewers.iter().map(|r| r.uuid.clone()).collect();
            let mut states: Vec<ReviewerStatus> = reviewers
                .into_iter()
                .map(|reviewer| {
                    let took_part = participants.iter().find(|p| {
                        let uuid = p.user.as_ref().and_then(|u| u.uuid.as_deref());
                        uuid.is_some() && uuid == reviewer.uuid.as_deref()
                    });
                    let state = match took_part {
                        Some(p) => verdict(p).unwrap_or(if p.participated_on.is_some() {
                            ReviewState::Commented
                        } else {
                            ReviewState::Requested
                        }),
                        None => ReviewState::Requested,
                    };
                    entry(reviewer.into_person(), state)
                })
                .collect();
            // Anyone can approve or ask for changes without having been
            // asked to review: Bitbucket lists them as participants only.
            // Those who only commented stay in the conversation.
            for participant in participants {
                let Some(state) = verdict(&participant) else {
                    continue;
                };
                let Some(user) = participant.user else {
                    continue;
                };
                if user.uuid.is_some() && asked.contains(&user.uuid) {
                    continue;
                }
                states.push(entry(user.into_person(), state));
            }
            Ok(Some(states))
        })
    }

    fn can_remove_reviewers(&self) -> bool {
        true
    }

    /// Sends the pull request back with its reviewers less `reviewer`,
    /// keeping its other fields.
    fn remove_reviewer<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        reviewer: &'a Reviewer,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let Reviewer::Person(name) = reviewer else {
                return Err(Error::NotFound);
            };
            let pull = self.pull_reviewers(token, full_name, number).await?;
            let uuid = if name.starts_with('{') {
                name.clone()
            } else {
                member_uuid(&pull.reviewers, name)?
            };
            self.update_pull(token, full_name, number, |fields| {
                if let Some(Value::Array(reviewers)) = fields.get_mut("reviewers") {
                    reviewers.retain(|r| {
                        !r["uuid"]
                            .as_str()
                            .is_some_and(|u| u.eq_ignore_ascii_case(&uuid))
                    });
                }
                Ok(())
            })
            .await
        })
    }

    fn can_set_draft(&self) -> bool {
        true
    }

    /// Bitbucket keeps drafts in their own `draft` flag, not the title.
    fn set_draft<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
        number: u64,
        draft: bool,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            self.update_pull(token, full_name, number, |fields| {
                fields.insert("draft".to_owned(), json!(draft));
                Ok(())
            })
            .await?;
            Ok(None)
        })
    }

    fn can_list_involved(&self) -> bool {
        true
    }

    fn can_list_review_requests(&self) -> bool {
        false
    }

    /// The account's own open pull requests, from each workspace it can
    /// see. Bitbucket can't list the ones that ask it for a review across
    /// repositories.
    fn involved_pull_requests<'a>(
        &'a self,
        token: &'a str,
        involvement: Involvement,
    ) -> BoxFuture<'a, Result<Vec<InvolvedPull>>> {
        Box::pin(async move {
            if involvement == Involvement::ReviewRequested {
                return Err(Error::Rejected(
                    "Bitbucket can't list the pull requests that ask you for a review across repositories."
                        .to_owned(),
                ));
            }
            let response = self
                .send(Request::get(format!("{API}/user")), Some(token))
                .await?;
            let user: User = parse(&response.body)?;
            let me = user.uuid.unwrap_or(user.username);
            let workspaces = self.workspaces(token).await?;
            let me = &me;
            let pages: Vec<Result<Values<Pull>>> =
                stream::iter(workspaces.into_iter().take(MAX_WORKSPACES))
                    .map(|workspace| async move {
                        let url = format!(
                            "{API}/workspaces/{}/pullrequests/{}?state=OPEN&sort=-updated_on&pagelen={PER_PAGE}",
                            percent_encode(&workspace),
                            percent_encode(me)
                        );
                        let response = self.send(Request::get(url), Some(token)).await?;
                        parse(&response.body)
                    })
                    .buffered(WORKSPACES_AT_ONCE)
                    .collect()
                    .await;
            // A workspace that refuses, say for wanting single sign-on,
            // doesn't hide the others' pull requests.
            let mut out = Vec::new();
            let mut failed = None;
            let mut answered = false;
            for page in pages {
                let page = match page {
                    Ok(page) => page,
                    Err(error) => {
                        failed.get_or_insert(error);
                        continue;
                    }
                };
                answered = true;
                for pull in page.values {
                    let Some(repository) = pull
                        .destination
                        .repository
                        .as_ref()
                        .map(|r| r.full_name.clone())
                    else {
                        continue;
                    };
                    let pull = pull.into_pull_request(&repository);
                    out.push(InvolvedPull { repository, pull });
                }
            }
            if let (false, Some(error)) = (answered, failed) {
                return Err(error);
            }
            // RFC 3339 in UTC sorts as text.
            out.sort_by(|a, b| b.pull.updated_at.cmp(&a.pull.updated_at));
            Ok(out)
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
        Box::pin(self.repository_inbox(token, full_name))
    }

    fn can_list_all_notifications(&self) -> bool {
        true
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

    /// Bitbucket keeps no read state: the app keeps it.
    fn mark_notification_read<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Bitbucket keeps no read state: the app keeps it.
    fn mark_all_notifications_read<'a>(
        &'a self,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn can_fork(&self) -> bool {
        true
    }

    /// Forks into the workspace named after the account, or the only one
    /// it has: Bitbucket needs the workspace named.
    fn fork<'a>(
        &'a self,
        token: &'a str,
        full_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteRepository>> {
        Box::pin(async move {
            let username = self.current_user(token).await?.username;
            let mut workspaces = self.workspaces(token).await?;
            let workspace = if let Some(own) = workspaces
                .iter()
                .find(|slug| slug.eq_ignore_ascii_case(&username))
            {
                own.clone()
            } else if workspaces.len() == 1 {
                workspaces.remove(0)
            } else {
                return Err(Error::Rejected(
                    "None of your workspaces is named after your account, so Bonsai can't tell which to fork into. Fork it on Bitbucket instead."
                        .to_owned(),
                ));
            };
            let response = self
                .send(
                    Request::post(
                        format!("{}/forks", repo_url(full_name)?),
                        json!({ "workspace": { "slug": workspace } }).to_string(),
                    )
                    .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(parse::<Repo>(&response.body)?.into_remote())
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
                "{}/{}/{number}/comments",
                repo_url(full_name)?,
                item_path(kind)?
            );
            let response = self
                .send(
                    Request::post(url, json!({ "content": { "raw": body } }).to_string())
                        .header("Content-Type", "application/json"),
                    Some(token),
                )
                .await?;
            Ok(parse::<CommentBody>(&response.body)?.into_comment())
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
            let url = format!(
                "{}/{}/{number}/comments/{id}",
                repo_url(full_name)?,
                item_path(kind)?
            );
            self.send(
                Request::put(url, json!({ "content": { "raw": body } }).to_string())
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
            let url = format!(
                "{}/{}/{number}/comments/{id}",
                repo_url(full_name)?,
                item_path(kind)?
            );
            self.send(Request::delete(url), Some(token)).await?;
            Ok(())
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
            let repo = repo_url(full_name)?;
            let request = match (kind, open) {
                (ItemKind::PullRequest, false) => {
                    Request::post(format!("{repo}/pullrequests/{number}/decline"), "{}")
                }
                (ItemKind::PullRequest, true) => {
                    return Err(Error::Rejected(
                        "Bitbucket can't reopen a declined pull request.".to_owned(),
                    ));
                }
                (ItemKind::Issue, _) => return Err(no_issues()),
            };
            self.send(
                request.header("Content-Type", "application/json"),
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
            if edit.labels.is_some() {
                return Err(Error::Rejected("Bitbucket has no labels.".to_owned()));
            }
            if kind == ItemKind::Issue {
                return Err(no_issues());
            }
            let mut fields = serde_json::Map::new();
            if let Some(title) = &edit.title {
                fields.insert("title".to_owned(), json!(title));
            }
            if let Some(text) = &edit.body {
                fields.insert("description".to_owned(), json!(text));
            }
            if let Some(base) = &edit.base {
                fields.insert(
                    "destination".to_owned(),
                    json!({ "branch": { "name": base } }),
                );
            }
            if fields.is_empty() {
                return Ok(());
            }
            self.update_pull(token, full_name, number, |current| {
                current.extend(fields);
                Ok(())
            })
            .await
        })
    }

    fn repo_labels<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<Vec<Label>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn pull_request_ref(&self, _: u64) -> Option<String> {
        None
    }
}

#[derive(Deserialize)]
struct PullRequestCommit {
    hash: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    author: CommitAuthor,
    links: Option<CommitLinks>,
}

#[derive(Deserialize, Default)]
struct CommitAuthor {
    #[serde(default)]
    raw: String,
    user: Option<CommitUser>,
}

#[derive(Deserialize)]
struct CommitUser {
    display_name: String,
}

#[derive(Deserialize)]
struct CommitLinks {
    html: Option<CommitLink>,
}

#[derive(Deserialize)]
struct CommitLink {
    href: String,
}

/// `Ada Lovelace <ada@example.com>` without the address.
fn author_name(raw: &str) -> String {
    raw.split('<').next().unwrap_or_default().trim().to_owned()
}

#[derive(Deserialize)]
struct DiffStat {
    status: String,
    #[serde(default)]
    lines_added: u32,
    #[serde(default)]
    lines_removed: u32,
    old: Option<DiffPath>,
    new: Option<DiffPath>,
}

#[derive(Deserialize)]
struct DiffPath {
    path: String,
}

#[derive(Deserialize)]
struct CommitHash {
    hash: String,
}

#[derive(Deserialize)]
struct BuildStatus {
    key: String,
    name: Option<String>,
    state: String,
    url: Option<String>,
}

/// Where a pull request's conversation lives. Issues have none: Bitbucket
/// Cloud took its issue tracker away (CHANGE-3071).
fn item_path(kind: ItemKind) -> Result<&'static str> {
    match kind {
        ItemKind::PullRequest => Ok("pullrequests"),
        ItemKind::Issue => Err(no_issues()),
    }
}

fn no_issues() -> Error {
    Error::Rejected("Bitbucket no longer has an issue tracker.".to_owned())
}

/// The UUID of the member called `name`: a nickname, which Bitbucket
/// doesn't keep unique, or failing that a display name.
fn member_uuid(members: &[Participant], name: &str) -> Result<String> {
    let mut named: Vec<&str> = members
        .iter()
        .filter(|m| {
            m.nickname
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .filter_map(|m| m.uuid.as_deref())
        .collect();
    if named.is_empty() {
        named = members
            .iter()
            .filter(|m| m.display_name.as_deref() == Some(name))
            .filter_map(|m| m.uuid.as_deref())
            .collect();
    }
    named.dedup();
    match named[..] {
        [uuid] => Ok(uuid.to_owned()),
        [] => Err(Error::Rejected(format!(
            "{name} isn't a member of this repository's workspace."
        ))),
        _ => Err(Error::Rejected(format!(
            "More than one member of this workspace is called {name}. Ask them on Bitbucket instead."
        ))),
    }
}

fn repo_url(full_name: &str) -> Result<String> {
    let (workspace, slug) = full_name.split_once('/').ok_or(Error::NotFound)?;
    Ok(format!(
        "{API}/repositories/{}/{}",
        percent_encode(workspace),
        percent_encode(slug)
    ))
}

fn page_url(first: String, cursor: Option<&String>) -> Result<String> {
    match cursor {
        Some(cursor) if cursor.starts_with(&format!("{API}/")) => Ok(cursor.clone()),
        Some(_) => Err(Error::Rejected(
            "That page link is not from Bitbucket.".to_owned(),
        )),
        None => Ok(first),
    }
}

/// How many pages of 100 comments are read for one pull request or issue.
const COMMENT_PAGES: usize = 10;
/// How many of a pull request's commits are read at most, 100 a page, as
/// on the other hosts.
const MOST_COMMITS: usize = 1000;

/// How many pages of 50 of a pull request's activity are read.
const ACTIVITY_PAGES: usize = 4;

/// One entry of a pull request's activity log: a comment, which is read
/// with the comments, or one of these.
#[derive(Deserialize)]
struct Activity {
    update: Option<ActivityUpdate>,
    approval: Option<ActivityVote>,
    changes_requested: Option<ActivityVote>,
}

/// The pull request as a change left it. Bitbucket does not say what
/// changed, so each is compared with the one before.
#[derive(Deserialize)]
struct ActivityUpdate {
    /// `OPEN`, `MERGED`, `DECLINED` or `SUPERSEDED`.
    state: Option<String>,
    title: Option<String>,
    date: Option<String>,
    /// Who made the change.
    author: Option<Participant>,
}

#[derive(Deserialize)]
struct ActivityVote {
    date: Option<String>,
    user: Option<Participant>,
}

/// A name for the line an event makes: the display name, which is what
/// Bitbucket shows, or else the nickname.
fn actor_name(who: Option<Participant>) -> String {
    who.and_then(|w| w.display_name.filter(|n| !n.is_empty()).or(w.nickname))
        .unwrap_or_default()
}

/// The events an activity log holds, oldest first. `activity` is newest
/// first, as Bitbucket lists it; `complete` is whether it reaches back to
/// the start of the log.
fn activity_events(mut activity: Vec<Activity>, complete: bool) -> Vec<TimelineEvent> {
    let mut events = Vec::new();
    let mut updates = Vec::new();
    // Oldest first, so the stable sorts below keep entries with the same
    // date in the order they happened.
    activity.reverse();
    for entry in activity {
        for (vote, kind) in [
            (entry.approval, EventKind::Approved),
            (entry.changes_requested, EventKind::ChangesRequested),
        ] {
            if let Some(ActivityVote {
                date: Some(date),
                user,
            }) = vote
            {
                events.push(TimelineEvent {
                    actor: actor_name(user),
                    created_at: date,
                    kind,
                });
            }
        }
        if let Some(update) = entry.update
            && update.date.is_some()
        {
            updates.push(update);
        }
    }
    updates.sort_by(|a, b| a.date.cmp(&b.date));
    // A whole log starts from an open pull request, so even its first
    // entry can be a merge. Of a log read only so far, the oldest entry
    // read is where the pull request stood before: nothing to show.
    let mut before: Option<(Option<String>, Option<String>)> =
        complete.then(|| (Some("OPEN".to_owned()), None));
    for update in updates {
        let Some(date) = update.date else { continue };
        let actor = actor_name(update.author);
        if let Some((state, title)) = &before {
            let mut push = |kind| {
                events.push(TimelineEvent {
                    actor: actor.clone(),
                    created_at: date.clone(),
                    kind,
                });
            };
            if let (Some(from), Some(to)) = (title, &update.title)
                && from != to
            {
                push(EventKind::Renamed {
                    from: from.clone(),
                    to: to.clone(),
                });
            }
            if *state != update.state {
                match update.state.as_deref() {
                    Some("MERGED") => push(EventKind::Merged),
                    Some("DECLINED" | "SUPERSEDED") => push(EventKind::Closed),
                    Some("OPEN") if state.is_some() => push(EventKind::Reopened),
                    _ => {}
                }
            }
        }
        before = Some((update.state, update.title));
    }
    events.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    events
}

/// A user as pull requests and issues show them: Bitbucket leaves out the
/// username there.
#[derive(Deserialize)]
struct Participant {
    display_name: Option<String>,
    nickname: Option<String>,
    links: Option<UserLinks>,
    /// `{…}`, which is how reviewers are asked for.
    uuid: Option<String>,
}

/// A pull request's reviewers and how each took part.
#[derive(Deserialize)]
struct PullReviewers {
    #[serde(default)]
    reviewers: Vec<Participant>,
    #[serde(default)]
    participants: Vec<ReviewParticipant>,
}

/// Someone's part in a pull request.
#[derive(Deserialize)]
struct ReviewParticipant {
    user: Option<Participant>,
    #[serde(default)]
    approved: bool,
    /// `approved`, `changes_requested` or none.
    state: Option<String>,
    /// When they last approved or commented.
    participated_on: Option<String>,
}

/// One of a workspace's members.
#[derive(Deserialize)]
struct Membership {
    user: Participant,
}

#[derive(Deserialize)]
struct WorkspaceAccess {
    workspace: Slug,
}

impl Participant {
    fn into_person(self) -> Person {
        Person {
            username: self
                .nickname
                .or_else(|| self.display_name.clone())
                .unwrap_or_default(),
            display_name: self.display_name.filter(|n| !n.is_empty()),
            avatar_url: self.links.and_then(|l| l.avatar).map(|a| a.href),
        }
    }
}

#[derive(Deserialize)]
struct HtmlLinks {
    html: Href,
}

#[derive(Deserialize)]
struct FullName {
    full_name: String,
}

#[derive(Deserialize)]
struct Endpoint {
    branch: Branch,
    commit: Option<CommitHash>,
    repository: Option<FullName>,
}

/// How many of the pull requests that hold a commit are read.
const COMMIT_PULLS: usize = 10;

/// A pull request as the list of those that hold a commit names it.
#[derive(Deserialize)]
struct PullId {
    id: u64,
}

#[derive(Deserialize)]
struct Pull {
    id: u64,
    title: String,
    description: Option<String>,
    author: Option<Participant>,
    state: String,
    #[serde(default)]
    draft: bool,
    source: Endpoint,
    destination: Endpoint,
    #[serde(default)]
    reviewers: Vec<Participant>,
    /// Only when asked for with `fields`.
    #[serde(default)]
    participants: Vec<inbox::PullParticipant>,
    comment_count: Option<u32>,
    created_on: String,
    updated_on: String,
    links: HtmlLinks,
}

impl Pull {
    fn into_pull_request(self, full_name: &str) -> PullRequest {
        let state = match self.state.as_str() {
            "MERGED" => ItemState::Merged,
            "DECLINED" | "SUPERSEDED" => ItemState::Closed,
            _ if self.draft => ItemState::Draft,
            _ => ItemState::Open,
        };
        PullRequest {
            number: self.id,
            title: self.title,
            body: self.description.unwrap_or_default(),
            author: self.author.map_or_default(Participant::into_person),
            state,
            head_sha: self.source.commit.map(|c| c.hash),
            head: self.source.branch.name,
            // No repository is a fork that is gone: still a fork, whose
            // branch isn't this repository's branch of the same name.
            head_fork: match self.source.repository {
                Some(repo) => Some(repo.full_name).filter(|r| !r.eq_ignore_ascii_case(full_name)),
                None => Some(crate::types::UNKNOWN_FORK.to_owned()),
            },
            base: self.destination.branch.name,
            auto_merge: false,
            labels: Vec::new(),
            assignees: Vec::new(),
            milestone: None,
            reviewers: self
                .reviewers
                .into_iter()
                .map(|r| Reviewer::Person(r.into_person().username))
                .collect(),
            comments: self.comment_count,
            created_at: self.created_on,
            updated_at: self.updated_on,
            web_url: self.links.html.href,
        }
    }
}

/// A pull request's comments as Bitbucket lists them, all at one
/// place, told apart: its conversation, and the comments on its diff's
/// lines, each with its thread's place.
fn split_comments(all: Vec<CommentBody>) -> Discussion {
    // A reply names its parent; its thread is the first comment's.
    let parents: std::collections::HashMap<u64, Option<u64>> = all
        .iter()
        .map(|c| (c.id, c.parent.as_ref().map(|p| p.id)))
        .collect();
    let root = |mut id: u64| {
        for _ in 0..32 {
            match parents.get(&id).copied().flatten() {
                Some(parent) => id = parent,
                None => break,
            }
        }
        id
    };
    let places: std::collections::HashMap<u64, Place> = all
        .iter()
        .filter_map(|c| {
            let inline = c.inline.as_ref()?;
            let (start_line, old_start_line) = inline.start();
            Some((
                c.id,
                Place {
                    path: inline.path.clone(),
                    line: inline.to,
                    old_line: inline.to.is_none().then_some(inline.from).flatten(),
                    start_line,
                    old_start_line,
                    resolved: c.resolution.as_ref().is_some_and(|r| !r.is_null()),
                },
            ))
        })
        .collect();
    let (mut conversation, mut on_lines) = (Vec::new(), Vec::new());
    for c in all.into_iter().filter(|c| !c.deleted) {
        // The conversation's are the ones that aren't on a line
        // themselves; a thread's are those under a comment that is.
        let general = c.inline.is_none();
        let thread = root(c.id);
        match places.get(&thread) {
            Some(place) => {
                let place = place.clone();
                let comment = c.into_comment();
                if general {
                    conversation.push(comment.clone());
                }
                on_lines.push(LineComment {
                    start_line: place.start_line,
                    old_start_line: place.old_start_line,
                    path: place.path,
                    line: place.line,
                    old_line: place.old_line,
                    thread: thread.to_string(),
                    resolved: place.resolved,
                    comment,
                });
            }
            None if general => conversation.push(c.into_comment()),
            None => {}
        }
    }
    (conversation, on_lines)
}

#[derive(Deserialize)]
struct CommentBody {
    #[serde(default)]
    id: u64,
    parent: Option<CommentId>,
    resolution: Option<serde_json::Value>,
    user: Option<Participant>,
    content: Option<Content>,
    #[serde(default)]
    deleted: bool,
    created_on: String,
    inline: Option<Inline>,
}

/// Where a thread of line comments sits.
#[derive(Clone)]
struct Place {
    path: String,
    line: Option<u32>,
    old_line: Option<u32>,
    start_line: Option<u32>,
    old_start_line: Option<u32>,
    resolved: bool,
}

#[derive(Deserialize)]
struct CommentId {
    id: u64,
}

#[derive(Deserialize)]
struct Inline {
    path: String,
    /// The line in the old file: the last, of a comment on several.
    from: Option<u32>,
    /// The line in the new file: the last, of a comment on several.
    to: Option<u32>,
    /// The first line of a comment on several lines, in the old file.
    #[serde(default)]
    start_from: Option<u32>,
    /// The first line of a comment on several lines, in the new file.
    #[serde(default)]
    start_to: Option<u32>,
}

impl Inline {
    /// A range's first line as a [`LineComment`] has it, `(start_line,
    /// old_start_line)`, and neither for a comment on one line.
    ///
    /// A start that is the comment's own line on its side is no start:
    /// an unchanged line has both of its numbers, and may come with both
    /// of them as its start too. Of the starts that are left, the one on
    /// the side the comment ends on is taken (`to`'s, the new file's,
    /// when it has one), and the other side's when that is the only one:
    /// a comment from a removed line to an added one.
    fn start(&self) -> (Option<u32>, Option<u32>) {
        let new = self.start_to.filter(|start| self.to != Some(*start));
        let old = self.start_from.filter(|start| self.from != Some(*start));
        let ends_new = self.to.is_some();
        match new {
            Some(start) if ends_new || old.is_none() => (Some(start), None),
            _ => (None, old),
        }
    }
}

/// Where a new inline comment goes: `to` is its line in the new file and
/// `from` its line in the old one, and for a comment on several lines
/// `start_to` or `start_from` is the first of them. A range is all on its
/// last line's side: a first line on the other side starts it at the line
/// after.
fn inline_place(target: &LineTarget) -> Result<serde_json::Value> {
    let mut inline = json!({ "path": target.path });
    match (target.new_line, target.old_line) {
        (Some(line), _) => {
            inline["to"] = json!(line);
            let start = target
                .start
                .map(|start| start.new_line.unwrap_or(start.start_position.1));
            if let Some(start) = start.filter(|start| *start < line) {
                inline["start_to"] = json!(start);
            }
        }
        (None, Some(line)) => {
            inline["from"] = json!(line);
            let start = target
                .start
                .map(|start| start.old_line.unwrap_or(start.start_position.0));
            if let Some(start) = start.filter(|start| *start < line) {
                inline["start_from"] = json!(start);
            }
        }
        (None, None) => return Err(Error::Rejected("Pick a line to comment on.".into())),
    }
    Ok(inline)
}

impl CommentBody {
    fn into_comment(self) -> Comment {
        Comment {
            id: crate::types::comment_id(self.id),
            author: self.user.map_or_default(Participant::into_person),
            body: self.content.and_then(|c| c.raw).unwrap_or_default(),
            created_at: self.created_on,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct Content {
    raw: Option<String>,
}

/// Bitbucket's slug for a name: lowercase, with runs of other characters
/// turned into one `-`.
#[must_use]
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

#[derive(Deserialize)]
struct Values<T> {
    values: Vec<T>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct Href {
    href: String,
}

#[derive(Deserialize)]
struct UserLinks {
    avatar: Option<Href>,
}

#[derive(Deserialize)]
struct User {
    username: String,
    display_name: Option<String>,
    links: Option<UserLinks>,
    uuid: Option<String>,
}

#[derive(Deserialize)]
struct Slug {
    slug: String,
}

#[derive(Deserialize)]
struct NamedHref {
    name: String,
    href: String,
}

#[derive(Deserialize)]
struct RepoLinks {
    html: Href,
    #[serde(default)]
    clone: Vec<NamedHref>,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
    slug: String,
    description: Option<String>,
    is_private: bool,
    parent: Option<Value>,
    mainbranch: Option<Branch>,
    links: RepoLinks,
    updated_on: Option<String>,
    workspace: Slug,
}

impl Repo {
    fn into_remote(self) -> RemoteRepository {
        let clone = |name: &str| {
            self.links
                .clone
                .iter()
                .find(|l| l.name == name)
                .map(|l| l.href.clone())
        };
        // Bitbucket puts the viewer's name in the HTTPS URL; leave it out so
        // the URL works for whoever signs in.
        let https = clone("https").map_or_else(
            || format!("https://{HOST}/{}.git", self.full_name),
            |url| strip_user(&url),
        );
        let ssh = clone("ssh");
        RemoteRepository {
            owner: self.workspace.slug,
            name: self.slug,
            description: self.description.filter(|d| !d.is_empty()),
            private: self.is_private,
            fork: self.parent.is_some_and(|p| !p.is_null()),
            archived: false,
            default_branch: self.mainbranch.map(|b| b.name),
            clone_https: https,
            clone_ssh: ssh,
            web_url: self.links.html.href,
            updated_at: self.updated_on,
            stars: None,
            language: None,
            full_name: self.full_name,
        }
    }
}

fn strip_user(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            format!("{scheme}://{host}/{path}")
        }
        None => url.to_owned(),
    }
}

/// Splits a unified diff into each file's hunks, keyed by its new path (or
/// its old path when deleted). Files with no hunks, such as binaries, are
/// left out.
fn split_diff(diff: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    let mut hunks = String::new();
    let mut flush = |path: &mut Option<String>, hunks: &mut String| {
        if let Some(path) = path.take()
            && !hunks.is_empty()
        {
            out.push((path, hunks.trim_end_matches('\n').to_owned()));
        }
        hunks.clear();
    };
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(&mut path, &mut hunks);
            // `a/old b/new`; the `+++` line below names it exactly.
            path = rest.rsplit_once(" b/").map(|(_, new)| new.to_owned());
        } else if !hunks.is_empty() || line.starts_with("@@") {
            hunks.push_str(line);
            hunks.push('\n');
        } else if let Some(new) = line.strip_prefix("+++ b/") {
            path = Some(new.to_owned());
        } else if line == "+++ /dev/null" {
            // Deleted: keep the old path from the `---` line.
        } else if let Some(old) = line.strip_prefix("--- a/") {
            path = Some(old.to_owned());
        }
    }
    flush(&mut path, &mut hunks);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_urls() {
        assert_eq!(slug(" My Repo (v2)! "), "my-repo-v2");
        assert_eq!(slug("api_server.rs"), "api_server.rs");
        assert_eq!(
            strip_user("https://ada@bitbucket.org/team/app.git"),
            "https://bitbucket.org/team/app.git"
        );
        let api = BitbucketCredential::decode("ada@example.com:ATATT3x");
        assert_eq!(api.git_password(), "ATATT3x");
        assert!(!format!("{api:?}").contains("ATATT"));
        assert_eq!(BitbucketCredential::decode(&api.encode()), api);
        assert_eq!(
            BitbucketCredential::decode("oauthtoken"),
            BitbucketCredential::OAuth("oauthtoken".into())
        );
    }
}
