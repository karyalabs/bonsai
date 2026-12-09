//! Bitbucket Cloud's Inbox, which Bitbucket has no API for, made from pull
//! requests (see [`crate::pull_inbox`]): the open ones that ask the
//! account for a review it hasn't given, and its own ones with someone
//! else's comment, approval or change request, or a failed build.
//!
//! One read of the whole inbox asks for the account (1), its workspaces
//! (1), and in the first [`MOST_WORKSPACES`] of them its own open pull
//! requests (1 each) and its most recently updated repositories (1 each);
//! then the review requests in the [`MOST_REPOSITORIES`] most recently
//! updated of those (1 each), and the builds of its
//! [`MOST_AUTHORED`] most recently updated pull requests (1 each): at most
//! 27 requests, every [`POLL_SECONDS`]. A repository's own Inbox asks for
//! the account, one list of pull requests and the builds.

use futures::stream::{self, StreamExt as _};
use serde::Deserialize;

use super::{API, Bitbucket, Participant, Pull, User, Values, parse, repo_url};
use crate::{
    HttpClient, Notification, NotificationPoll, Request, Result, percent_encode,
    pull_inbox::{self, Event, MOST_AUTHORED, POLL_SECONDS, Why},
};

/// The most workspaces whose pull requests and repositories are read.
const MOST_WORKSPACES: usize = 5;
/// The most repositories searched for pull requests that ask for a review:
/// Bitbucket can't search for them across repositories.
const MOST_REPOSITORIES: usize = 10;
/// How many requests are under way at once.
const AT_ONCE: usize = 3;
/// What a pull request list leaves out but the inbox needs: who took part
/// and how, and who was asked to review (`+` percent-encoded).
const FIELDS: &str = "fields=%2Bvalues.participants,%2Bvalues.reviewers";

/// Someone's part in a pull request.
#[derive(Deserialize)]
pub(super) struct PullParticipant {
    user: Option<Participant>,
    #[serde(default)]
    approved: bool,
    /// `approved`, `changes_requested` or none.
    state: Option<String>,
    /// When they last approved or commented.
    participated_on: Option<String>,
}

#[derive(Deserialize)]
struct RepoUpdated {
    full_name: String,
    updated_on: Option<String>,
}

#[derive(Deserialize)]
struct Status {
    state: String,
    updated_on: Option<String>,
}

/// Whether two Bitbucket UUIDs are the same, braces or not.
fn same(a: &str, b: &str) -> bool {
    a.trim_matches(['{', '}'])
        .eq_ignore_ascii_case(b.trim_matches(['{', '}']))
}

fn is_me(participant: &PullParticipant, me: &str) -> bool {
    participant
        .user
        .as_ref()
        .and_then(|u| u.uuid.as_deref())
        .is_some_and(|uuid| same(uuid, me))
}

impl<C: HttpClient> Bitbucket<C> {
    /// The account's UUID, which pull requests name people by.
    async fn my_uuid(&self, token: &str) -> Result<String> {
        let response = self
            .send(Request::get(format!("{API}/user")), Some(token))
            .await?;
        let user: User = parse(&response.body)?;
        Ok(user.uuid.unwrap_or(user.username))
    }

    async fn pulls(&self, token: &str, url: String) -> Result<Vec<Pull>> {
        let response = self.send(Request::get(url), Some(token)).await?;
        let page: Values<Pull> = parse(&response.body)?;
        Ok(page.values)
    }

    /// When the newest failed build of a pull request finished, if any.
    async fn failed_build(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<String>> {
        let url = format!(
            "{}/pullrequests/{number}/statuses?pagelen=20&sort=-updated_on",
            repo_url(full_name)?
        );
        let response = match self.send(Request::get(url), Some(token)).await {
            Ok(response) => response,
            Err(error) if pull_inbox::only_there(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Ok(page) = parse::<Values<Status>>(&response.body) else {
            return Ok(None);
        };
        Ok(page
            .values
            .into_iter()
            .filter(|s| s.state == "FAILED")
            .filter_map(|s| s.updated_on)
            .max_by(|a, b| pull_inbox::utc(a).cmp(&pull_inbox::utc(b))))
    }

    /// The inbox items among `pulls`, each with the repository it's in.
    async fn inbox_items(
        &self,
        token: &str,
        me: &str,
        pulls: Vec<(String, Pull)>,
    ) -> Result<Vec<Notification>> {
        let mut out = Vec::new();
        let mut authored = Vec::new();
        for (repository, mut pull) in pulls {
            if pull.state != "OPEN" {
                continue;
            }
            let participants = std::mem::take(&mut pull.participants);
            let mine = pull
                .author
                .as_ref()
                .and_then(|a| a.uuid.as_deref())
                .is_some_and(|uuid| same(uuid, me));
            let others = participants.iter().filter(|p| !is_me(p, me));
            let url = format!("https://bitbucket.org/{repository}");
            if mine {
                let events: Vec<Event> = others
                    .filter_map(|p| {
                        let at = p.participated_on.clone()?;
                        let why = match p.state.as_deref() {
                            Some("changes_requested") => Why::ChangesRequested,
                            Some("approved") => Why::Approved,
                            _ if p.approved => Why::Approved,
                            _ => Why::Comment,
                        };
                        Some(Event { at, why })
                    })
                    .collect();
                let pull = pull.into_pull_request(&repository);
                authored.push((repository, url, pull, events));
                continue;
            }
            let asked = pull
                .reviewers
                .iter()
                .any(|r| r.uuid.as_deref().is_some_and(|uuid| same(uuid, me)))
                || participants.iter().any(|p| is_me(p, me));
            let acted = participants
                .iter()
                .any(|p| is_me(p, me) && (p.approved || p.state.is_some()));
            if !asked || acted {
                continue;
            }
            let at = others
                .filter_map(|p| p.participated_on.clone())
                .chain([pull.created_on.clone()])
                .max_by(|a, b| pull_inbox::utc(a).cmp(&pull_inbox::utc(b)))
                .unwrap_or_default();
            let pull = pull.into_pull_request(&repository);
            out.push(pull_inbox::review_request(&repository, &url, &pull, &at));
        }
        // Builds only for the most recently updated few.
        authored.sort_by(|a, b| b.2.updated_at.cmp(&a.2.updated_at));
        let looked: Vec<(String, u64)> = authored
            .iter()
            .take(MOST_AUTHORED)
            .map(|(repository, _, pull, _)| (repository.clone(), pull.number))
            .collect();
        let builds: Vec<Result<Option<String>>> = stream::iter(looked)
            .map(|(repository, number)| async move {
                self.failed_build(token, &repository, number).await
            })
            .buffered(AT_ONCE)
            .collect()
            .await;
        let builds = builds.into_iter().collect::<Result<Vec<_>>>()?;
        for (index, (repository, url, pull, mut events)) in authored.into_iter().enumerate() {
            if let Some(Some(at)) = builds.get(index) {
                events.push(Event {
                    at: at.clone(),
                    why: Why::CiFailed,
                });
            }
            out.extend(pull_inbox::activity(&repository, &url, &pull, &events));
        }
        Ok(out)
    }

    /// The inbox for one repository: its open pull requests that ask the
    /// account for a review or that it opened.
    pub(super) async fn repository_inbox(
        &self,
        token: &str,
        full_name: &str,
    ) -> Result<Vec<Notification>> {
        let me = self.my_uuid(token).await?;
        let q = format!("state=\"OPEN\" AND (reviewers.uuid=\"{me}\" OR author.uuid=\"{me}\")");
        let url = format!(
            "{}/pullrequests?state=OPEN&pagelen=50&sort=-updated_on&q={}&{FIELDS}",
            repo_url(full_name)?,
            percent_encode(&q)
        );
        let pulls = self.pulls(token, url).await?;
        let pulls = pulls
            .into_iter()
            .map(|p| (full_name.to_owned(), p))
            .collect();
        Ok(pull_inbox::finish(
            self.inbox_items(token, &me, pulls).await?,
        ))
    }

    /// The inbox across the account's workspaces.
    pub(super) async fn whole_inbox(&self, token: &str) -> Result<NotificationPoll> {
        let me = self.my_uuid(token).await?;
        let workspaces: Vec<String> = self
            .workspaces(token)
            .await?
            .into_iter()
            .take(MOST_WORKSPACES)
            .collect();
        // The account's own pull requests, and the repositories to look
        // for review requests in, from each workspace.
        let own: Vec<Result<Vec<Pull>>> = stream::iter(workspaces.clone())
            .map(|workspace| {
                let url = format!(
                    "{API}/workspaces/{}/pullrequests/{}?state=OPEN&sort=-updated_on&pagelen=20&{FIELDS}",
                    percent_encode(&workspace),
                    percent_encode(&me)
                );
                self.pulls(token, url)
            })
            .buffered(AT_ONCE)
            .collect()
            .await;
        let repos: Vec<Result<Values<RepoUpdated>>> = stream::iter(workspaces)
            .map(|workspace| async move {
                let url = format!(
                    "{API}/repositories/{}?role=member&sort=-updated_on&pagelen={MOST_REPOSITORIES}&fields=values.full_name,values.updated_on",
                    percent_encode(&workspace)
                );
                let response = self.send(Request::get(url), Some(token)).await?;
                parse(&response.body)
            })
            .buffered(AT_ONCE)
            .collect()
            .await;
        let mut failed = None;
        let mut answered = false;
        let mut pulls: Vec<(String, Pull)> = Vec::new();
        for result in own {
            match result {
                Ok(list) => {
                    answered = true;
                    for pull in list {
                        if let Some(repository) = pull
                            .destination
                            .repository
                            .as_ref()
                            .map(|r| r.full_name.clone())
                        {
                            pulls.push((repository, pull));
                        }
                    }
                }
                Err(error) if pull_inbox::only_there(&error) => {
                    failed.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        let mut recent: Vec<RepoUpdated> = Vec::new();
        for result in repos {
            match result {
                Ok(page) => recent.extend(page.values),
                Err(error) if pull_inbox::only_there(&error) => {
                    failed.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        recent.sort_by(|a, b| b.updated_on.cmp(&a.updated_on));
        recent.truncate(MOST_REPOSITORIES);
        let q = percent_encode(&format!("state=\"OPEN\" AND reviewers.uuid=\"{me}\""));
        let asked: Vec<(String, Result<Vec<Pull>>)> = stream::iter(recent)
            .map(|repo| {
                let url = repo_url(&repo.full_name).map(|base| {
                    format!(
                        "{base}/pullrequests?state=OPEN&pagelen=20&sort=-updated_on&q={q}&{FIELDS}"
                    )
                });
                async move {
                    let result = match url {
                        Ok(url) => self.pulls(token, url).await,
                        Err(error) => Err(error),
                    };
                    (repo.full_name, result)
                }
            })
            .buffered(AT_ONCE)
            .collect()
            .await;
        for (repository, result) in asked {
            match result {
                Ok(list) => {
                    answered = true;
                    pulls.extend(list.into_iter().map(|p| (repository.clone(), p)));
                }
                Err(error) if pull_inbox::only_there(&error) => {
                    failed.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        // A workspace that refuses, say for wanting single sign-on,
        // doesn't hide the others'; trouble that isn't one workspace's
        // has failed the read by now.
        if let (false, Some(error)) = (answered, failed) {
            return Err(error);
        }
        Ok(NotificationPoll {
            notifications: Some(pull_inbox::finish(
                self.inbox_items(token, &me, pulls).await?,
            )),
            last_modified: None,
            poll_interval: Some(POLL_SECONDS),
        })
    }
}
