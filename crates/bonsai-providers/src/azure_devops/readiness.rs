//! Why an Azure DevOps pull request can't be completed yet: its merge
//! status, and the branch policies evaluated on it.

use serde::Deserialize;

use super::{AzureDevOps, VERSION};
use crate::{Error, ForkHead, HttpClient, MergeBlocker, MergeReadiness, Result, percent_encode};

/// The policy types Bonsai names (their ids are the same in every
/// organization).
const MINIMUM_REVIEWERS: &str = "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd";
const BUILD: &str = "0609b952-1397-4640-95ec-e00a01b2c241";
const REQUIRED_REVIEWERS: &str = "fd2167ab-b0be-447a-8ec8-39368250530e";

impl<C: HttpClient> AzureDevOps<C> {
    pub(super) async fn readiness(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<MergeReadiness>> {
        let pull: Pull = self
            .get(
                token,
                format!("{}?{VERSION}", self.pull_api(full_name, number)?),
            )
            .await?;
        let evaluations = match &pull.repository {
            Some(repository) => {
                let artifact = format!(
                    "vstfs:///CodeReview/CodeReviewId/{}/{number}",
                    repository.project.id
                );
                let url = format!(
                    "{}/policy/evaluations?artifactId={}&api-version=7.1-preview.1",
                    self.project_api(full_name)?,
                    percent_encode(&artifact)
                );
                match self.get::<Evaluations>(token, url).await {
                    Ok(list) => list.into_vec(),
                    // A project that won't list its policies (404, 403)
                    // leaves what the pull request itself says. One that
                    // couldn't be reached hasn't said there are none:
                    // the read fails, to be made again.
                    Err(error) if error.is_no_answer() => return Err(error),
                    Err(_) => Vec::new(),
                }
            }
            None => Vec::new(),
        };
        let mut readiness = readiness(&pull, &evaluations);
        if let Some(source) = &pull.fork_source {
            readiness.fork = self.fork(token, full_name, source).await?;
        }
        Ok(Some(readiness))
    }

    /// Where the fork a pull request comes from is, or `None` when it
    /// can't be read, such as one in a project the viewer can't see. It
    /// is asked for by its id at the organization, since a fork may be in
    /// another project.
    async fn fork(
        &self,
        token: &str,
        full_name: &str,
        source: &ForkSource,
    ) -> Result<Option<ForkHead>> {
        let Some(id) = source
            .repository
            .as_ref()
            .and_then(|r| r.id.as_deref())
            .filter(|id| !id.is_empty())
        else {
            return Ok(None);
        };
        let (org, _, _) = super::parts(full_name)?;
        let url = format!(
            "{}/{}/_apis/git/repositories/{}?{VERSION}",
            self.instance.base,
            percent_encode(org),
            percent_encode(id)
        );
        // A fork that is gone, or that the viewer can't see, is left
        // unknown; trouble reaching the host is said, so what was read
        // before stays and is asked for again.
        let fork: ForkRepository = match self.get(token, url).await {
            Ok(fork) => fork,
            Err(
                Error::NotFound
                | Error::Rejected(_)
                | Error::Status { status: 403, .. }
                | Error::Parse { .. },
            ) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(https_url) = fork.remote_url.filter(|url| !url.is_empty()) else {
            return Ok(None);
        };
        Ok(Some(ForkHead {
            // A fork is a repository of its own, in a project: its name
            // is what tells it from the others.
            owner: fork.name,
            https_url,
            ssh_url: fork.ssh_url.filter(|url| !url.is_empty()),
            // Who may push to a fork's branch is its own permissions'
            // to say.
            maintainers_can_push: None,
        }))
    }
}

fn readiness(pull: &Pull, evaluations: &[Evaluation]) -> MergeReadiness {
    let mut blockers = Vec::new();
    if pull.is_draft {
        blockers.push(MergeBlocker::Draft);
    }
    match pull.merge_status.as_deref() {
        Some("conflicts") => blockers.push(MergeBlocker::Conflicts),
        Some("queued") => blockers.push(MergeBlocker::Checking),
        Some("failure") => blockers.push(MergeBlocker::Other(
            pull.merge_failure_message
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "Azure DevOps couldn't merge it.".to_owned()),
        )),
        _ => {}
    }
    let name = |e: &Evaluation| {
        e.configuration
            .settings
            .as_ref()
            .and_then(|s| s.display_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| e.configuration.kind.display_name.clone())
    };
    let (mut failing, mut pending) = (Vec::new(), Vec::new());
    let unmet = evaluations.iter().filter(|e| {
        e.configuration.is_blocking
            && e.configuration.is_enabled
            && matches!(
                e.status.as_str(),
                "queued" | "running" | "rejected" | "broken"
            )
    });
    for evaluation in unmet {
        let kind = &evaluation.configuration.kind;
        if kind.id.eq_ignore_ascii_case(BUILD) {
            if evaluation.status == "rejected" || evaluation.status == "broken" {
                failing.push(name(evaluation));
            } else {
                pending.push(name(evaluation));
            }
        } else if kind.id.eq_ignore_ascii_case(MINIMUM_REVIEWERS) {
            let approved = pull.reviewers.iter().filter(|r| r.vote >= 5).count();
            let rejected: Vec<String> = pull
                .reviewers
                .iter()
                .filter(|r| r.vote < 0)
                .map(Reviewer::name)
                .collect();
            if !rejected.is_empty() {
                blockers.push(MergeBlocker::ChangesRequested(rejected));
            }
            blockers.push(MergeBlocker::Approvals {
                approved: u32::try_from(approved).unwrap_or(u32::MAX),
                required: evaluation
                    .configuration
                    .settings
                    .as_ref()
                    .and_then(|s| s.minimum_approver_count)
                    .filter(|n| *n > 0),
                requested: pull
                    .reviewers
                    .iter()
                    .filter(|r| r.vote == 0 && !r.is_container)
                    .map(Reviewer::name)
                    .collect(),
            });
        } else if kind.id.eq_ignore_ascii_case(REQUIRED_REVIEWERS) {
            // The people the policy put on it as required who haven't
            // approved yet.
            let waiting: Vec<String> = pull
                .reviewers
                .iter()
                .filter(|r| r.is_required && r.vote < 5)
                .map(Reviewer::name)
                .collect();
            let blocker = MergeBlocker::Other(if waiting.is_empty() {
                format!("The {} policy isn't met yet.", name(evaluation))
            } else {
                format!("Waiting for required reviewers: {}.", waiting.join(", "))
            });
            // Each path's policy is evaluated on its own, and names the
            // same people.
            if !blockers.contains(&blocker) {
                blockers.push(blocker);
            }
        } else if kind.display_name == "Comment requirements" {
            blockers.push(MergeBlocker::UnresolvedConversations(None));
        } else {
            blockers.push(MergeBlocker::Other(format!(
                "The {} policy isn't met yet.",
                name(evaluation)
            )));
        }
    }
    if !failing.is_empty() {
        blockers.push(MergeBlocker::ChecksFailing(failing));
    }
    if !pending.is_empty() {
        blockers.push(MergeBlocker::ChecksPending(pending));
    }
    if blockers.is_empty() && pull.merge_status.as_deref() == Some("rejectedByPolicy") {
        blockers.push(MergeBlocker::Other(
            "A branch policy rejects the merge.".to_owned(),
        ));
    }
    MergeReadiness {
        blockers,
        merge_queue: None,
        fork: None,
        bypass: None,
        state: None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    #[serde(default)]
    is_draft: bool,
    merge_status: Option<String>,
    merge_failure_message: Option<String>,
    #[serde(default)]
    reviewers: Vec<Reviewer>,
    repository: Option<Repository>,
    /// The fork its source branch is in, when it isn't this repository.
    fork_source: Option<ForkSource>,
}

#[derive(Deserialize)]
struct ForkSource {
    repository: Option<ForkId>,
}

#[derive(Deserialize)]
struct ForkId {
    id: Option<String>,
}

/// `GET {org}/_apis/git/repositories/{id}`: a fork, as Git reaches it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkRepository {
    name: String,
    remote_url: Option<String>,
    ssh_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reviewer {
    /// 10 approved, 5 approved with suggestions, 0 no vote, -5 waiting
    /// for the author, -10 rejected.
    #[serde(default)]
    vote: i32,
    display_name: Option<String>,
    unique_name: Option<String>,
    /// A group asked to review.
    #[serde(default)]
    is_container: bool,
    /// Required, rather than optional: a policy or a person made it so.
    #[serde(default)]
    is_required: bool,
}

impl Reviewer {
    fn name(&self) -> String {
        self.display_name
            .clone()
            .or_else(|| self.unique_name.clone())
            .unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct Repository {
    project: Project,
}

#[derive(Deserialize)]
struct Project {
    id: String,
}

/// The documented answer is a bare array; Azure DevOps lists usually come
/// wrapped in `value`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Evaluations {
    Wrapped { value: Vec<Evaluation> },
    Bare(Vec<Evaluation>),
}

impl Evaluations {
    fn into_vec(self) -> Vec<Evaluation> {
        match self {
            Self::Wrapped { value } | Self::Bare(value) => value,
        }
    }
}

#[derive(Deserialize)]
struct Evaluation {
    configuration: Configuration,
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Configuration {
    #[serde(default)]
    is_blocking: bool,
    #[serde(default)]
    is_enabled: bool,
    settings: Option<Settings>,
    #[serde(rename = "type")]
    kind: PolicyType,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    /// A build policy's own name, when it was given one.
    display_name: Option<String>,
    /// How many approvals the minimum reviewers policy asks for.
    minimum_approver_count: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyType {
    id: String,
    #[serde(default)]
    display_name: String,
}
