//! Azure DevOps' Inbox, which Azure DevOps has no API for, made from pull
//! requests (see [`crate::pull_inbox`]): the active ones that ask the
//! account for its vote, and its own ones with someone else's comment or
//! vote, or a failed pull request build.
//!
//! One read of the whole inbox asks for the account (1) and the
//! organization's projects (1); then, in the [`MOST_PROJECTS`] most
//! recently changed projects, the pull requests that ask for its review
//! and the ones it opened (2 each); then the threads of its
//! [`MOST_AUTHORED`] newest pull requests (1 each) and the failed pull
//! request builds in their projects (1 each, [`MOST_BUILD_PROJECTS`] at
//! most): at most 30 requests, every [`POLL_SECONDS`]. A repository's own
//! Inbox asks for the account, its active pull requests, and the threads
//! and builds of the account's own.

use futures::stream::{self, StreamExt as _};
use serde::Deserialize;
use serde_json::Value;

use super::{AzureDevOps, Build, List, PER_PAGE, Pull, VERSION, parts};
use crate::{
    HttpClient, Notification, NotificationPoll, Result, percent_encode,
    pull_inbox::{self, Event, MOST_AUTHORED, POLL_SECONDS, Why},
};

/// The most projects searched, most recently changed first.
const MOST_PROJECTS: usize = 10;
/// The most projects whose failed builds are read.
const MOST_BUILD_PROJECTS: usize = 3;
/// How many requests are under way at once.
const AT_ONCE: usize = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    name: String,
    last_update_time: Option<String>,
}

/// A string property of a thread, as Azure keeps them: `{"$value": …}`.
fn property<'a>(properties: Option<&'a Value>, name: &str) -> Option<&'a str> {
    properties?.get(name)?.get("$value")?.as_str()
}

/// What someone else's vote, as a thread names it, says.
fn vote_why(vote: &str) -> Option<Why> {
    match vote.trim().parse::<i32>().ok()? {
        v if v > 0 => Some(Why::Approved),
        v if v < 0 => Some(Why::ChangesRequested),
        _ => None,
    }
}

/// The project of `org/project/repo`.
fn project_of(full_name: &str) -> Option<(String, String)> {
    let (org, project, _) = parts(full_name).ok()?;
    Some((org.to_owned(), project.to_owned()))
}

impl<C: HttpClient> AzureDevOps<C> {
    /// What others did on one of the account's pull requests, from its
    /// threads: comments and votes.
    async fn thread_events(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        me: &str,
    ) -> Result<Vec<Event>> {
        let threads = match self.threads(token, full_name, number).await {
            Ok(threads) => threads,
            Err(error) if pull_inbox::only_there(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut events = Vec::new();
        for thread in threads {
            let kind = property(thread.properties.as_ref(), "CodeReviewThreadType");
            let vote = property(thread.properties.as_ref(), "CodeReviewVoteResult");
            for comment in &thread.comments {
                if comment.is_deleted
                    || comment.author.is_container
                    || comment.author.id.eq_ignore_ascii_case(me)
                    || comment.published_date.is_empty()
                {
                    continue;
                }
                let why = if comment.is_text() {
                    Some(Why::Comment)
                } else if kind == Some("VoteUpdate") {
                    vote.and_then(vote_why)
                } else {
                    None
                };
                if let Some(why) = why {
                    events.push(Event {
                        at: comment.published_date.clone(),
                        why,
                    });
                }
            }
        }
        Ok(events)
    }

    /// Failed pull request builds in a project since `since`, by pull
    /// request number: when each finished.
    async fn failed_builds(
        &self,
        token: &str,
        org: &str,
        project: &str,
        since: &str,
    ) -> Result<Vec<(u64, String)>> {
        let url = format!(
            "{}/{}/{}/_apis/build/builds?reasonFilter=pullRequest&resultFilter=failed&queryOrder=finishTimeDescending&minTime={}&$top=50&{VERSION}",
            self.instance.base,
            percent_encode(org),
            percent_encode(project),
            percent_encode(since)
        );
        // A project without Pipelines, or one this token can't read.
        let list = match self.get::<List<Build>>(token, url).await {
            Ok(list) => list,
            Err(error) if pull_inbox::only_there(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(list
            .value
            .into_iter()
            .filter_map(|build| {
                let number = build
                    .trigger_info
                    .get("pr.number")
                    .and_then(|n| n.parse().ok())
                    .or_else(|| {
                        build
                            .source_branch
                            .as_deref()?
                            .strip_prefix("refs/pull/")?
                            .strip_suffix("/merge")?
                            .parse()
                            .ok()
                    })?;
                Some((number, build.finish_time.or(build.queue_time)?))
            })
            .collect())
    }

    /// The inbox items among `pulls`, each with the repository it's in.
    async fn inbox_items(
        &self,
        token: &str,
        me: &str,
        pulls: Vec<(String, Pull)>,
    ) -> Result<Vec<Notification>> {
        let mut out = Vec::new();
        let mut authored: Vec<(String, Pull)> = Vec::new();
        for (full_name, pull) in pulls {
            if pull.status != "active" {
                continue;
            }
            if pull.created_by.id.eq_ignore_ascii_case(me) {
                if !authored.iter().any(|(_, p)| p.id == pull.id) {
                    authored.push((full_name, pull));
                }
                continue;
            }
            // Waiting for its vote: asked, and not voted or declined.
            let waiting = pull
                .reviewers
                .iter()
                .any(|r| r.id.eq_ignore_ascii_case(me) && r.vote == 0 && !r.has_declined);
            if !waiting {
                continue;
            }
            let home = self.instance.web_home(&full_name);
            let at = pull.creation_date.clone();
            let pull = pull.into_pull_request(&home);
            out.push(pull_inbox::review_request(&full_name, &home, &pull, &at));
        }
        // Azure says when a pull request opened, not when it last changed.
        authored.sort_by(|a, b| b.1.creation_date.cmp(&a.1.creation_date));
        authored.truncate(MOST_AUTHORED);
        let looked: Vec<(String, u64)> = authored
            .iter()
            .map(|(full_name, pull)| (full_name.clone(), pull.id))
            .collect();
        let events: Vec<Result<Vec<Event>>> = stream::iter(looked)
            .map(|(full_name, number)| async move {
                self.thread_events(token, &full_name, number, me).await
            })
            .buffered(AT_ONCE)
            .collect()
            .await;
        let events = events.into_iter().collect::<Result<Vec<_>>>()?;
        let mut projects: Vec<(String, String, String)> = Vec::new();
        for (full_name, pull) in &authored {
            let Some((org, project)) = project_of(full_name) else {
                continue;
            };
            match projects
                .iter_mut()
                .find(|(o, p, _)| *o == org && *p == project)
            {
                Some((_, _, since)) => {
                    if pull.creation_date < *since {
                        since.clone_from(&pull.creation_date);
                    }
                }
                None => projects.push((org, project, pull.creation_date.clone())),
            }
        }
        projects.truncate(MOST_BUILD_PROJECTS);
        let failed: Vec<(u64, String)> = stream::iter(projects)
            .map(|(org, project, since)| async move {
                self.failed_builds(token, &org, &project, &since).await
            })
            .buffered(AT_ONCE)
            .collect::<Vec<Result<_>>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        for ((full_name, pull), mut events) in authored.into_iter().zip(events) {
            events.extend(
                failed
                    .iter()
                    .filter(|(number, _)| *number == pull.id)
                    .map(|(_, at)| Event {
                        at: at.clone(),
                        why: Why::CiFailed,
                    }),
            );
            let home = self.instance.web_home(&full_name);
            let pull = pull.into_pull_request(&home);
            out.extend(pull_inbox::activity(&full_name, &home, &pull, &events));
        }
        Ok(out)
    }

    /// The inbox for one repository: its active pull requests that ask the
    /// account for a vote or that it opened.
    pub(super) async fn repository_inbox(
        &self,
        token: &str,
        full_name: &str,
    ) -> Result<Vec<Notification>> {
        let (org, _, _) = parts(full_name)?;
        let me = self.me(token, org).await?;
        let list: List<Pull> = self
            .get(
                token,
                format!(
                    "{}/pullrequests?searchCriteria.status=active&$top={PER_PAGE}&{VERSION}",
                    self.repo_api(full_name)?
                ),
            )
            .await?;
        let pulls = list
            .value
            .into_iter()
            .map(|pull| (full_name.to_owned(), pull))
            .collect();
        Ok(pull_inbox::finish(
            self.inbox_items(token, &me.id, pulls).await?,
        ))
    }

    /// The inbox across the organization's most recently changed projects.
    pub(super) async fn whole_inbox(&self, token: &str) -> Result<NotificationPoll> {
        let org = self.organization()?;
        let me = self.me(token, org).await?;
        let org_api = format!("{}/{}/_apis", self.instance.base, percent_encode(org));
        let mut projects: List<Project> = self
            .get(token, format!("{org_api}/projects?$top=100&{VERSION}"))
            .await?;
        projects
            .value
            .sort_by(|a, b| b.last_update_time.cmp(&a.last_update_time));
        let mut searches = Vec::new();
        for project in projects.value.into_iter().take(MOST_PROJECTS) {
            for who in ["reviewerId", "creatorId"] {
                searches.push(format!(
                    "{}/{}/{}/_apis/git/pullrequests?searchCriteria.status=active&searchCriteria.{who}={}&$top={PER_PAGE}&{VERSION}",
                    self.instance.base,
                    percent_encode(org),
                    percent_encode(&project.name),
                    percent_encode(&me.id),
                ));
            }
        }
        let results: Vec<Result<List<Pull>>> = stream::iter(searches)
            .map(|url| self.get::<List<Pull>>(token, url))
            .buffered(AT_ONCE)
            .collect()
            .await;
        let mut pulls = Vec::new();
        let mut first_error = None;
        let mut any_ok = false;
        for result in results {
            match result {
                Ok(list) => {
                    any_ok = true;
                    for pull in list.value {
                        let Some(repository) = pull.repository.as_ref() else {
                            continue;
                        };
                        let full_name =
                            format!("{org}/{}/{}", repository.project.name, repository.name);
                        pulls.push((full_name, pull));
                    }
                }
                // A project without Repos, or one this token can't read.
                Err(error) if pull_inbox::only_there(&error) => {
                    first_error.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        if !any_ok && let Some(error) = first_error {
            return Err(error);
        }
        Ok(NotificationPoll {
            notifications: Some(pull_inbox::finish(
                self.inbox_items(token, &me.id, pulls).await?,
            )),
            last_modified: None,
            poll_interval: Some(POLL_SECONDS),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Why, property, vote_why};

    #[test]
    fn reads_a_vote_thread() {
        let properties = serde_json::json!({
            "CodeReviewThreadType": {"$type": "System.String", "$value": "VoteUpdate"},
            "CodeReviewVoteResult": {"$type": "System.String", "$value": "-5"}
        });
        assert_eq!(
            property(Some(&properties), "CodeReviewThreadType"),
            Some("VoteUpdate")
        );
        assert_eq!(
            property(Some(&properties), "CodeReviewVoteResult").and_then(vote_why),
            Some(Why::ChangesRequested)
        );
        assert_eq!(vote_why("10"), Some(Why::Approved));
        assert_eq!(vote_why("0"), None);
    }
}
