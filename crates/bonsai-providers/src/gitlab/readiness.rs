//! Why a GitLab merge request can't be merged yet: its
//! `detailed_merge_status`, with its approvals and reviewers for the
//! details that status leaves out. And its project's merge train, which
//! is its merge queue: whether the project has trains, whether the merge
//! request is on its target branch's, and where.

use serde::Deserialize;

use super::GitLab;
use crate::{
    Bypass, Error, ForkHead, HttpClient, ItemState, MergeBlocker, MergeQueue, MergeReadiness,
    QueueEntryState, Request, Result, percent_encode,
};

impl<C: HttpClient> GitLab<C> {
    pub(super) async fn readiness(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<MergeReadiness>> {
        let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
        // Approvals and reviewers fill in who; a host that won't say
        // (404, or 403 on a tier or for a role without them) still has
        // the status. One that couldn't be reached hasn't said: the read
        // fails, to be made again, rather than a merge request reading
        // as one nobody approved or asked changes of. The approvals are
        // asked with the merge request.
        let (response, approvals, project) = futures::join!(
            self.send(Request::get(url.clone()), Some(token)),
            self.send(Request::get(format!("{url}/approvals")), Some(token)),
            self.send(Request::get(self.project_url(full_name)), Some(token)),
        );
        let merge: MergeRequest = self.parse(&response?.body)?;
        // Merge trains are a setting of the project, on the tiers that
        // have them; a host that won't say has none. One that couldn't
        // be reached hasn't said: the read fails, to be made again,
        // rather than a train's branch reading as one without.
        let trains = match project {
            Ok(response) => self
                .parse::<TrainSetting>(&response.body)
                .is_ok_and(|project| project.merge_trains_enabled),
            Err(error) if absent(&error) => false,
            Err(error) => return Err(error),
        };
        let merge_queue = if trains {
            Some(self.train(token, full_name, number, &merge).await?)
        } else {
            None
        };
        let approvals = match approvals {
            Ok(response) => self.parse::<ApprovalState>(&response.body).ok(),
            Err(error) if absent(&error) => None,
            Err(error) => return Err(error),
        };
        let reviewers = if merge.detailed_merge_status == "requested_changes" {
            match self
                .send(Request::get(format!("{url}/reviewers")), Some(token))
                .await
            {
                Ok(response) => self.parse::<Vec<ReviewerState>>(&response.body).ok(),
                Err(error) if absent(&error) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let fork = match (merge.source_project_id, merge.target_project_id) {
            (Some(source), Some(target)) if source != target => {
                self.fork(token, source, merge.allow_collaboration).await?
            }
            _ => None,
        };
        let mut readiness = readiness(merge, approvals, reviewers.unwrap_or_default());
        readiness.fork = fork;
        readiness.merge_queue = merge_queue;
        Ok(Some(readiness))
    }

    /// Where merge request `number` stands on its target branch's merge
    /// train: GitLab answers 404 for one that isn't on it, as for one
    /// set to board once its pipeline passes, which `merge` says.
    async fn train(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        merge: &MergeRequest,
    ) -> Result<MergeQueue> {
        let trains = format!("{}/merge_trains", self.project_url(full_name));
        let off = MergeQueue {
            train: true,
            ..MergeQueue::default()
        };
        // Not on the train: set to board it, or not.
        let waiting = if merge.boards_train() {
            MergeQueue {
                queued: true,
                entry: Some(QueueEntryState::Scheduled),
                ..off.clone()
            }
        } else {
            off.clone()
        };
        let car: Car = match self
            .send(
                Request::get(format!("{trains}/merge_requests/{number}")),
                Some(token),
            )
            .await
        {
            Ok(response) => match self.parse(&response.body) {
                Ok(car) => car,
                Err(_) => return Ok(waiting),
            },
            Err(error) if absent(&error) => return Ok(waiting),
            // The network's trouble, the host's, or a rate limit: not
            // an answer that it is off the train.
            Err(error) => return Err(error),
        };
        let entry = match car.status.as_str() {
            "idle" | "fresh" | "stale" => None,
            // Its pipeline passed, and it is being merged: it can no
            // longer be taken off.
            "merging" => Some(QueueEntryState::Locked),
            // A car that merged, or was skipped, has left the train.
            _ => return Ok(waiting),
        };
        // The REST API gives no place: it is the car's among the
        // train's, oldest first.
        let position = match merge.target_branch.as_deref() {
            Some(branch) => {
                let url = format!(
                    "{trains}/{}?scope=active&sort=asc&per_page=100",
                    percent_encode(branch)
                );
                match self.send(Request::get(url), Some(token)).await {
                    Ok(response) => self
                        .parse::<Vec<Car>>(&response.body)
                        .ok()
                        .and_then(|cars| cars.iter().position(|c| c.id == car.id))
                        .and_then(|at| u32::try_from(at + 1).ok()),
                    Err(error) if absent(&error) => None,
                    Err(error) => return Err(error),
                }
            }
            None => None,
        };
        Ok(MergeQueue {
            queued: true,
            position,
            entry,
            ..off
        })
    }

    /// Adds merge request `number` to its target branch's merge train:
    /// now when its pipeline has passed, otherwise once it does.
    pub(super) async fn board_train(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        expected_head: Option<&str>,
    ) -> Result<()> {
        let url = format!(
            "{}/merge_trains/merge_requests/{number}",
            self.project_url(full_name)
        );
        let mut body = serde_json::json!({});
        if let Some(head) = expected_head {
            body["sha"] = serde_json::json!(head);
        }
        let post = |body: &serde_json::Value| {
            Request::post(url.clone(), body.to_string()).header("Content-Type", "application/json")
        };
        let first = match self.send(post(&body), Some(token)).await {
            Ok(_) => return Ok(()),
            Err(error) => super::head_moved(error),
        };
        // Refused while its pipeline runs, it is asked to board once the
        // pipeline has passed. GitLab says no more than that no way onto
        // the train is open now (before 17.5, that it failed to merge),
        // as it does for a draft or one still to be approved: the merge
        // request says which. `auto_merge` since GitLab 17.11; older
        // servers know only the name it replaced.
        if !no_way_on(&first) || !self.waits_for_pipeline(token, full_name, number).await {
            return Err(first);
        }
        body["auto_merge"] = serde_json::json!(true);
        body["when_pipeline_succeeds"] = serde_json::json!(true);
        match self.send(post(&body), Some(token)).await {
            Ok(_) => Ok(()),
            // Why it couldn't board now says more than why it can't later.
            Err(_) => Err(first),
        }
    }

    /// Whether merge request `number` waits for its pipeline before it
    /// can merge, and for nothing GitLab names before that.
    async fn waits_for_pipeline(&self, token: &str, full_name: &str, number: u64) -> bool {
        let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
        let Ok(response) = self.send(Request::get(url), Some(token)).await else {
            return false;
        };
        self.parse::<MergeRequest>(&response.body)
            .is_ok_and(|merge| {
                matches!(
                    merge.detailed_merge_status.as_str(),
                    "ci_still_running" | "ci_must_pass"
                )
            })
    }

    /// Takes merge request `number` off its merge train: GitLab does that
    /// by cancelling its auto-merge.
    pub(super) async fn leave_train(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<()> {
        let url = format!(
            "{}/merge_requests/{number}/cancel_merge_when_pipeline_succeeds",
            self.project_url(full_name)
        );
        self.send(Request::post(url, ""), Some(token)).await?;
        Ok(())
    }

    /// The fork project `id` a merge request comes from, or `None` when it
    /// can't be read, such as one that was deleted or is private. Trouble
    /// reaching the host is said, so what was read before stays and is
    /// asked for again: a fork's branch mustn't read as the repository's
    /// own.
    async fn fork(
        &self,
        token: &str,
        id: u64,
        allow_collaboration: Option<bool>,
    ) -> Result<Option<ForkHead>> {
        let url = format!("{}/projects/{id}", self.api);
        let project: Project = match self.send(Request::get(url), Some(token)).await {
            Ok(response) => match self.parse(&response.body) {
                Ok(project) => project,
                Err(_) => return Ok(None),
            },
            Err(error) if absent(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(ForkHead {
            owner: project.namespace.full_path,
            https_url: project.http_url_to_repo,
            ssh_url: project.ssh_url_to_repo,
            maintainers_can_push: allow_collaboration,
        }))
    }
}

/// Whether a read that failed with `error` says there is nothing to read
/// (404, or 403 for what the viewer may not see) or that what came back
/// can't be read, and not that the host couldn't be reached.
fn absent(error: &Error) -> bool {
    !error.is_no_answer()
}

/// Whether GitLab refused to put a merge request on its train with
/// `400 Bad request` because no way onto it is open now: since GitLab
/// 17.5 "No available merge train strategy", before it "Failed to
/// merge".
fn no_way_on(error: &Error) -> bool {
    let Error::Rejected(message) = error else {
        return false;
    };
    let reason = message
        .strip_prefix("400 Bad request")
        .map_or(message.as_str(), |rest| rest.trim_start_matches([' ', '-']))
        .trim();
    reason.eq_ignore_ascii_case("No available merge train strategy")
        || reason.eq_ignore_ascii_case("Failed to merge")
}

fn readiness(
    merge: MergeRequest,
    approvals: Option<ApprovalState>,
    reviewers: Vec<ReviewerState>,
) -> MergeReadiness {
    let status = merge.detailed_merge_status.as_str();
    let state = match merge.state.as_deref() {
        Some("opened") => Some(ItemState::Open),
        Some("merged") => Some(ItemState::Merged),
        Some("closed") => Some(ItemState::Closed),
        _ => None,
    };
    let mut blockers = Vec::new();
    if merge.draft || status == "draft_status" {
        blockers.push(MergeBlocker::Draft);
    }
    if merge.has_conflicts || status == "conflict" {
        blockers.push(MergeBlocker::Conflicts);
    }
    match status {
        "need_rebase" => blockers.push(MergeBlocker::Behind),
        "ci_must_pass" | "security_policy_pipeline_check" => {
            blockers.push(MergeBlocker::ChecksFailing(Vec::new()));
        }
        "ci_still_running" => blockers.push(MergeBlocker::ChecksPending(Vec::new())),
        "checking" | "unchecked" | "preparing" | "approvals_syncing" => {
            blockers.push(MergeBlocker::Checking);
        }
        "requested_changes" => blockers.push(MergeBlocker::ChangesRequested(
            reviewers
                .into_iter()
                .filter(|r| r.state == "requested_changes")
                .map(|r| r.user.username)
                .collect(),
        )),
        _ => {}
    }
    let left = approvals.as_ref().and_then(|a| a.approvals_left);
    if status == "not_approved" || left.is_some_and(|n| n > 0) {
        let approved_by: Vec<String> = approvals.as_ref().map_or_default(|a| {
            a.approved_by
                .iter()
                .map(|b| b.user.username.clone())
                .collect()
        });
        blockers.push(MergeBlocker::Approvals {
            approved: u32::try_from(approved_by.len()).unwrap_or(u32::MAX),
            required: approvals
                .as_ref()
                .and_then(|a| a.approvals_required)
                .filter(|n| *n > 0),
            requested: merge
                .reviewers
                .into_iter()
                .map(|r| r.username)
                .filter(|name| !approved_by.contains(name))
                .collect(),
        });
    }
    if status == "discussions_not_resolved" || merge.blocking_discussions_resolved == Some(false) {
        blockers.push(MergeBlocker::UnresolvedConversations(None));
    }
    let other = match status {
        "status_checks_must_pass" => Some("External status checks must pass."),
        "merge_request_blocked" => Some("Another merge request must merge first."),
        "merge_time" => Some("It can't merge before its scheduled time."),
        "jira_association_missing" => Some("The title or description must name a Jira issue."),
        "security_policy_violations" => Some("Its security policies must be satisfied."),
        "locked_paths" | "locked_lfs_files" => {
            Some("Files locked by someone else must be unlocked.")
        }
        "title_regex" => Some("Its title must match the project's required pattern."),
        "commits_status" => Some("Its source branch must exist and have commits."),
        _ => None,
    };
    if let Some(other) = other {
        blockers.push(MergeBlocker::Other(other.to_owned()));
    }
    MergeReadiness {
        blockers,
        merge_queue: None,
        fork: None,
        // GitLab works out the rules for this viewer: when it says the
        // merge request can merge, what else was read doesn't hold it.
        bypass: (status == "mergeable").then_some(Bypass::HostAllows),
        state,
    }
}

#[derive(Deserialize)]
struct MergeRequest {
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    has_conflicts: bool,
    blocking_discussions_resolved: Option<bool>,
    #[serde(default)]
    reviewers: Vec<Username>,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
    /// Whether members who can merge may push to a fork's branch.
    allow_collaboration: Option<bool>,
    /// `opened`, `closed`, `merged` or `locked`.
    state: Option<String>,
    target_branch: Option<String>,
    /// Whether it is set to merge, or on a train's project to board
    /// the train, once its pipeline passes.
    #[serde(default)]
    merge_when_pipeline_succeeds: bool,
    /// How it is set to: `add_to_merge_train_when_checks_pass`, say.
    /// GitLab 13 and older don't say.
    auto_merge_strategy: Option<String>,
}

impl MergeRequest {
    /// Whether it is set to board its branch's merge train once its
    /// pipeline passes, while it is open.
    fn boards_train(&self) -> bool {
        // A merged one may still say it was set to.
        self.state.as_deref().is_none_or(|state| state == "opened")
            && self.merge_when_pipeline_succeeds
            && self
                .auto_merge_strategy
                .as_deref()
                .is_none_or(|strategy| strategy.contains("train"))
    }
}

/// `GET /projects/:id`: whether the project merges through merge trains.
#[derive(Deserialize)]
struct TrainSetting {
    #[serde(default)]
    merge_trains_enabled: bool,
}

/// One merge request on a merge train.
#[derive(Deserialize)]
struct Car {
    id: u64,
    /// `idle`, `fresh` or `stale` while it is on the train, `merging`
    /// while it merges; `merged` or `skip_merged` once it has left.
    #[serde(default)]
    status: String,
}

/// `GET /projects/:id`: where a merge request's fork is.
#[derive(Deserialize)]
struct Project {
    http_url_to_repo: String,
    ssh_url_to_repo: Option<String>,
    namespace: Namespace,
}

#[derive(Deserialize)]
struct Namespace {
    full_path: String,
}

#[derive(Deserialize)]
struct Username {
    username: String,
}

/// `GET /projects/:id/merge_requests/:iid/approvals`: the counts are on
/// GitLab Enterprise Edition only.
#[derive(Deserialize)]
struct ApprovalState {
    approvals_required: Option<u32>,
    approvals_left: Option<u32>,
    #[serde(default)]
    approved_by: Vec<ApprovedBy>,
}

#[derive(Deserialize)]
struct ApprovedBy {
    user: Username,
}

/// One entry of `GET /projects/:id/merge_requests/:iid/reviewers`.
#[derive(Deserialize)]
struct ReviewerState {
    user: Username,
    #[serde(default)]
    state: String,
}
