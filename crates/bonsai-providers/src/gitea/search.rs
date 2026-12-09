//! Searching a repository's pull requests and issues on Gitea and
//! Forgejo, through the issue list's `q`, which also lists pull requests
//! (`type=pulls`) but without their branches: [`Gitea::pull`] reads one
//! in full when it is opened.

use std::fmt::Write as _;

use serde::Deserialize;

use super::{Gitea, IssueBody, PER_PAGE, Pull, next_link, state_param};
use crate::{
    Error, HttpClient, Issue, ItemQuery, ItemSearch, ItemState, Page, PullRequest, Request, Result,
    percent_encode,
};

impl<C: HttpClient> Gitea<C> {
    /// One page of `full_name`'s pull requests (or issues) that match
    /// `search`.
    async fn search_items(
        &self,
        token: &str,
        full_name: &str,
        pulls: bool,
        query: &ItemQuery,
        search: &ItemSearch,
    ) -> Result<(Vec<IssueBody>, Option<String>)> {
        let mut first = format!(
            "{}/issues?state={}&type={}&limit={PER_PAGE}",
            self.repo_url(full_name)?,
            state_param(query.state),
            if pulls { "pulls" } else { "issues" },
        );
        if !search.text.is_empty() {
            let _ = write!(first, "&q={}", percent_encode(&search.text));
        }
        if !search.labels.is_empty() {
            let _ = write!(
                first,
                "&labels={}",
                percent_encode(&search.labels.join(","))
            );
        }
        if let Some(milestone) = &search.milestone {
            let _ = write!(first, "&milestones={}", percent_encode(milestone));
        }
        if let Some(author) = &search.author {
            let _ = write!(first, "&created_by={}", percent_encode(author));
        }
        let url = self.page_url(first, query.cursor.as_ref())?;
        let response = match self.send(Request::get(url), Some(token)).await {
            // Gitea answers 404 for a `created_by` it has no user for,
            // such as a name half typed: nothing is theirs.
            Err(Error::NotFound) if search.author.is_some() => return Ok((Vec::new(), None)),
            response => response?,
        };
        let found: Vec<IssueBody> = self.parse(&response.body)?;
        // Gitea leaves out a label or a milestone it doesn't know rather
        // than finding nothing, so each result is checked: every label,
        // and the milestone.
        let items = found
            .into_iter()
            .filter(|item| item.pull_request.is_some() == pulls)
            .filter(|item| {
                search.milestone.as_ref().is_none_or(|wanted| {
                    item.milestone
                        .as_ref()
                        .is_some_and(|m| m.title.eq_ignore_ascii_case(wanted))
                })
            })
            .filter(|item| {
                search.labels.iter().all(|wanted| {
                    item.labels
                        .iter()
                        .any(|label| label.name.eq_ignore_ascii_case(wanted))
                })
            })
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
            items: items.into_iter().map(into_pull_request).collect(),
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
            items: items.into_iter().map(IssueBody::into_issue).collect(),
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

/// What the issue list says of a pull request.
#[derive(Deserialize)]
struct PullMeta {
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    draft: bool,
}

/// A pull request from the issue list, without its branches.
fn into_pull_request(item: IssueBody) -> PullRequest {
    let meta = item
        .pull_request
        .clone()
        .and_then(|meta| serde_json::from_value::<PullMeta>(meta).ok());
    let merged = meta.as_ref().is_some_and(|meta| meta.merged);
    let wip = ["WIP:", "[WIP]"]
        .iter()
        .any(|prefix| item.title.to_ascii_uppercase().starts_with(prefix));
    let draft = meta.is_some_and(|meta| meta.draft) || wip;
    let issue = item.into_issue();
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
