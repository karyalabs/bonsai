//! Searching a repository's pull requests and issues with GitHub's issue
//! search (`GET /search/issues`), which the list's filter uses to find
//! ones not loaded yet. Search allows 30 requests a minute, and its pull
//! requests come without their branches: [`GitHub::pull`] reads one in
//! full when it is opened.

use serde::Deserialize;

use super::{GitHub, IssueBody, PER_PAGE, Pull, next_link};
use crate::search::github_query;
use crate::{
    Error, HttpClient, Issue, ItemQuery, ItemSearch, ItemState, Page, PullRequest, Request, Result,
    percent_encode,
};

impl<C: HttpClient> GitHub<C> {
    /// One page of `full_name`'s pull requests (or issues) that match
    /// `search`, most recently updated first.
    async fn search_items(
        &self,
        token: &str,
        full_name: &str,
        pulls: bool,
        query: &ItemQuery,
        search: &ItemSearch,
    ) -> Result<(Vec<Found>, Option<String>)> {
        let q = github_query(full_name, pulls, query.state, search);
        let first = format!(
            "{}/search/issues?q={}&sort=updated&order=desc&per_page={PER_PAGE}",
            self.api,
            percent_encode(&q)
        );
        let url = self.page_url(first, query.cursor.as_ref())?;
        let response = match self.send(Request::get(url), Some(token)).await {
            // GitHub refuses (422) an `author:` it has no user for, such
            // as a name half typed: nothing is theirs.
            Err(Error::Rejected(message))
                if search.author.is_some() && message.contains("cannot be searched") =>
            {
                return Ok((Vec::new(), None));
            }
            response => response?,
        };
        let found: Results = self.parse(&response.body)?;
        // Only this repository's, should the query ever reach further.
        let repository = format!("{}/repos/{}", self.api, full_name).to_ascii_lowercase();
        let items = found
            .items
            .into_iter()
            .filter(|item| item.repository_url.to_ascii_lowercase() == repository)
            .filter(|item| item.issue.pull_request.is_some() == pulls)
            .collect();
        Ok((items, response.header("link").and_then(next_link)))
    }

    pub(super) async fn search_pulls(
        &self,
        token: &str,
        full_name: &str,
        query: &ItemQuery,
        search: &ItemSearch,
    ) -> Result<Page<PullRequest>> {
        let (items, next) = self
            .search_items(token, full_name, true, query, search)
            .await?;
        Ok(Page {
            items: items.into_iter().map(Found::into_pull_request).collect(),
            next,
        })
    }

    pub(super) async fn search_issues(
        &self,
        token: &str,
        full_name: &str,
        query: &ItemQuery,
        search: &ItemSearch,
    ) -> Result<Page<Issue>> {
        let (items, next) = self
            .search_items(token, full_name, false, query, search)
            .await?;
        Ok(Page {
            items: items.into_iter().map(|f| f.issue.into_issue()).collect(),
            next,
        })
    }

    /// Pull request `number` in full, branches and all.
    pub(super) async fn pull(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<PullRequest> {
        let url = format!("{}/pulls/{number}", self.repo_url(full_name)?);
        let response = self.send(Request::get(url), Some(token)).await?;
        Ok(self
            .parse::<Pull>(&response.body)?
            .into_pull_request(full_name))
    }
}

#[derive(Deserialize)]
struct Results {
    items: Vec<Found>,
}

/// A search result: an issue, or a pull request as an issue, with its
/// repository's API URL.
#[derive(Deserialize)]
struct Found {
    #[serde(flatten)]
    issue: IssueBody,
    repository_url: String,
    #[serde(default)]
    draft: bool,
}

#[derive(Deserialize)]
struct PullLinks {
    merged_at: Option<String>,
}

impl Found {
    /// A pull request without its branches.
    fn into_pull_request(self) -> PullRequest {
        let merged = self
            .issue
            .pull_request
            .clone()
            .and_then(|links| serde_json::from_value::<PullLinks>(links).ok())
            .is_some_and(|links| links.merged_at.is_some());
        let draft = self.draft;
        let issue = self.issue.into_issue();
        PullRequest {
            number: issue.number,
            title: issue.title,
            body: issue.body,
            author: issue.author,
            state: match issue.state {
                ItemState::Closed if merged => ItemState::Merged,
                ItemState::Open if draft => ItemState::Draft,
                state => state,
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
        }
    }
}
