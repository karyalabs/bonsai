//! Working on Azure DevOps pull requests with others: reviewers,
//! auto-complete, the pull requests across the organization's projects
//! the account is involved in, starting pipelines, and editing comments.

use futures::stream::{self, StreamExt as _};
use serde::Deserialize;
use serde_json::json;

use super::{
    AzureDevOps, IdentityRef, List, PER_PAGE, Pull, VERSION, parts,
    work_items::{COMMENTS_VERSION, comment_html},
};
use crate::{
    Error, HttpClient, InvolvedPull, Involvement, MergeMethod, MergeOptions, Person, Request,
    Result, RunInputs, Workflow, percent_encode,
};

/// The most teams of a project whose members are offered as reviewers.
const MOST_TEAMS: usize = 10;
/// The most projects of an organization searched for involved pull
/// requests, and how many are asked at once.
const MOST_PROJECTS: u32 = 100;
const AT_ONCE: usize = 6;
/// The identity that clears `autoCompleteSetBy`, as Azure's own CLI sends.
const NOBODY: &str = "00000000-0000-0000-0000-000000000000";

/// Someone who can be asked to review, with the id Azure names them by.
pub(super) struct Candidate {
    id: String,
    person: Person,
}

impl<C: HttpClient> AzureDevOps<C> {
    /// `{base}/{org}/_apis/projects/{project}`.
    fn project_ref(&self, full_name: &str) -> Result<String> {
        let (org, project, _) = parts(full_name)?;
        Ok(format!(
            "{}/{}/_apis/projects/{}",
            self.instance.base,
            percent_encode(org),
            percent_encode(project)
        ))
    }

    /// The members of the project's teams (the first few teams), people
    /// only, by name.
    pub(super) async fn candidates(&self, token: &str, full_name: &str) -> Result<Vec<Candidate>> {
        let project = self.project_ref(full_name)?;
        let teams: List<Team> = self
            .get(token, format!("{project}/teams?$top=100&{VERSION}"))
            .await?;
        let mut found: Vec<Candidate> = Vec::new();
        for team in teams.value.into_iter().take(MOST_TEAMS) {
            let members: List<TeamMember> = self
                .get(
                    token,
                    format!(
                        "{project}/teams/{}/members?$top=100&{VERSION}",
                        percent_encode(&team.id)
                    ),
                )
                .await?;
            for member in members.value {
                let identity = member.identity;
                if identity.is_container || identity.id.is_empty() {
                    continue;
                }
                if found.iter().any(|c| c.id == identity.id) {
                    continue;
                }
                found.push(Candidate {
                    id: identity.id,
                    person: IdentityRef {
                        id: String::new(),
                        display_name: identity.display_name,
                        unique_name: identity.unique_name,
                        image_url: identity.image_url,
                        is_container: false,
                    }
                    .into_person(),
                });
            }
        }
        found.sort_by_key(|c| c.person.name().to_lowercase());
        found.truncate(100);
        Ok(found)
    }

    pub(super) async fn reviewer_people(
        &self,
        token: &str,
        full_name: &str,
    ) -> Result<Vec<Person>> {
        Ok(self
            .candidates(token, full_name)
            .await?
            .into_iter()
            .map(|c| c.person)
            .collect())
    }

    /// Adds `reviewers`, people only, as optional reviewers, leaving anyone already on
    /// the pull request (and their vote) as they are.
    pub(super) async fn add_reviewers(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        reviewers: &[crate::Reviewer],
    ) -> Result<()> {
        let pull = self.pull(token, full_name, number).await?;
        let candidates = self.candidates(token, full_name).await?;
        let url = self.pull_api(full_name, number)?;
        for reviewer in reviewers {
            let crate::Reviewer::Person(username) = reviewer else {
                return Err(Error::Rejected(
                    "Bonsai can't ask an Azure DevOps group to review.".to_owned(),
                ));
            };
            let Some(candidate) = candidates
                .iter()
                .find(|c| c.person.username.eq_ignore_ascii_case(username))
            else {
                return Err(Error::Rejected(format!(
                    "{username} isn't on a team of this project."
                )));
            };
            if pull
                .reviewers
                .iter()
                .any(|r| r.id.eq_ignore_ascii_case(&candidate.id))
            {
                continue;
            }
            let _: serde_json::Value = self
                .send_json(
                    Request::put,
                    token,
                    format!(
                        "{url}/reviewers/{}?{VERSION}",
                        percent_encode(&candidate.id)
                    ),
                    &json!({ "vote": 0, "id": candidate.id, "isRequired": false }),
                )
                .await?;
        }
        Ok(())
    }

    /// Takes `reviewer` off the pull request, found among its reviewers
    /// by name for the id Azure removes them by.
    pub(super) async fn remove_pull_reviewer(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        reviewer: &crate::Reviewer,
    ) -> Result<()> {
        let pull = self.pull(token, full_name, number).await?;
        let id = pull
            .reviewers
            .iter()
            .find(|r| r.as_reviewer().is_some_and(|r| r.same_as(reviewer)))
            .map(|r| r.id.clone())
            .filter(|id| !id.is_empty())
            .ok_or(Error::NotFound)?;
        let url = self.pull_api(full_name, number)?;
        self.send(
            Request::delete(format!("{url}/reviewers/{}?{VERSION}", percent_encode(&id))),
            token,
            "application/json",
        )
        .await?;
        Ok(())
    }

    /// Sets auto-complete with `method`, keeping the pull request's other
    /// completion options (such as deleting the source branch), or with
    /// `None` cancels it.
    pub(super) async fn set_auto_complete(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        options: Option<&MergeOptions>,
    ) -> Result<()> {
        let Some(options) = options else {
            self.update_pull(
                token,
                full_name,
                number,
                &json!({ "autoCompleteSetBy": { "id": NOBODY } }),
            )
            .await?;
            return Ok(());
        };
        let (org, _, _) = parts(full_name)?;
        let me = self.me(token, org).await?;
        let pull = self.pull(token, full_name, number).await?;
        let method = options.method;
        let mut options =
            completion_options(pull.completion_options, options, pull.fork_source.is_some());
        // Options left from an attempt to complete it over its policies
        // must not make auto-complete do that.
        if let Some(kept) = options.as_object_mut() {
            kept.remove("bypassPolicy");
            kept.remove("bypassReason");
        }
        // Before REST 5.1 (Server 2019) a squash was a flag, and there was
        // no rebase.
        if self.cap().is_some_and(|cap| cap < (5, 1)) {
            if method == MergeMethod::Rebase {
                return Err(Error::Rejected(
                    "This Azure DevOps Server can't rebase pull requests.".to_owned(),
                ));
            }
            options["squashMerge"] = json!(method == MergeMethod::Squash);
        }
        self.update_pull(
            token,
            full_name,
            number,
            &json!({ "autoCompleteSetBy": { "id": me.id }, "completionOptions": options }),
        )
        .await?;
        Ok(())
    }

    /// Active pull requests in the organization's projects that the
    /// account opened, or that ask for its vote and haven't had it.
    pub(super) async fn involved(
        &self,
        token: &str,
        involvement: Involvement,
    ) -> Result<Vec<InvolvedPull>> {
        let org = self.organization()?;
        let me = self.me(token, org).await?;
        let org_api = format!("{}/{}/_apis", self.instance.base, percent_encode(org));
        let projects: List<Project> = self
            .get(
                token,
                format!("{org_api}/projects?$top={MOST_PROJECTS}&{VERSION}"),
            )
            .await?;
        let who = match involvement {
            Involvement::Authored => "creatorId",
            Involvement::ReviewRequested => "reviewerId",
        };
        let me_id = me.id.as_str();
        let results: Vec<Result<List<Pull>>> = stream::iter(projects.value)
            .map(|project| {
                let url = format!(
                    "{}/{}/{}/_apis/git/pullrequests?searchCriteria.status=active&searchCriteria.{who}={}&$top={PER_PAGE}&{VERSION}",
                    self.instance.base,
                    percent_encode(org),
                    percent_encode(&project.name),
                    percent_encode(me_id),
                );
                async move { self.get::<List<Pull>>(token, url).await }
            })
            .buffered(AT_ONCE)
            .collect()
            .await;
        let mut found = Vec::new();
        let mut first_error = None;
        let mut any_ok = false;
        for result in results {
            match result {
                Ok(list) => {
                    any_ok = true;
                    found.extend(list.value);
                }
                Err(error @ (Error::Unauthorized(_) | Error::Network { .. })) => return Err(error),
                // A project without Repos, or one this token can't read.
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if !any_ok && let Some(error) = first_error {
            return Err(error);
        }
        let mut pulls: Vec<InvolvedPull> = found
            .into_iter()
            .filter(|pull| match involvement {
                Involvement::Authored => true,
                // Waiting for its vote: asked, and not voted or declined.
                Involvement::ReviewRequested => pull
                    .reviewers
                    .iter()
                    .any(|r| r.id.eq_ignore_ascii_case(me_id) && r.vote == 0 && !r.has_declined),
            })
            .filter_map(|pull| {
                let repository = pull.repository.as_ref()?;
                let full_name = format!("{org}/{}/{}", repository.project.name, repository.name);
                let home = self.instance.web_home(&full_name);
                Some(InvolvedPull {
                    repository: full_name,
                    pull: pull.into_pull_request(&home),
                })
            })
            .collect();
        pulls.sort_by(|a, b| b.pull.created_at.cmp(&a.pull.created_at));
        pulls.truncate(PER_PAGE as usize);
        Ok(pulls)
    }

    /// The repository's pipelines that can be queued.
    pub(super) async fn pipelines(&self, token: &str, full_name: &str) -> Result<Vec<Workflow>> {
        let repo = self.repo_id(token, full_name).await?;
        let list: List<BuildDefinition> = self
            .get(
                token,
                format!(
                    "{}/build/definitions?repositoryId={}&repositoryType=TfsGit&queryOrder=definitionNameAscending&includeAllProperties=true&$top=100&{VERSION}",
                    self.project_api(full_name)?,
                    percent_encode(&repo)
                ),
            )
            .await?;
        Ok(list
            .value
            .into_iter()
            .filter(|d| !matches!(d.queue_status.as_deref(), Some("disabled" | "paused")))
            .map(|d| Workflow {
                id: d.id.to_string(),
                path: d
                    .process
                    .and_then(|p| p.yaml_filename)
                    .map(|f| f.trim_start_matches('/').to_owned())
                    .filter(|f| !f.is_empty())
                    .unwrap_or_else(|| "Classic pipeline".to_owned()),
                name: d.name,
            })
            .collect())
    }

    /// Queues pipeline `definition` on `branch`.
    pub(super) async fn queue_build(
        &self,
        token: &str,
        full_name: &str,
        definition: &str,
        branch: &str,
        inputs: &RunInputs,
    ) -> Result<()> {
        let id: u64 = definition.parse().map_err(|_| Error::NotFound)?;
        let mut body = json!({
            "definition": { "id": id },
            "sourceBranch": format!("refs/heads/{branch}"),
        });
        // A YAML pipeline's runtime parameters, as strings.
        if !inputs.inputs.is_empty() {
            body["templateParameters"] = serde_json::Value::Object(inputs.inputs_as_strings());
        }
        let _: serde_json::Value = self
            .send_json(
                Request::post,
                token,
                format!("{}/build/builds?{VERSION}", self.project_api(full_name)?),
                &body,
            )
            .await?;
        Ok(())
    }

    /// A pull request comment's URL, from its `thread/comment` id.
    fn comment_url(&self, full_name: &str, number: u64, id: &str) -> Result<String> {
        let (thread, comment) = id.split_once('/').ok_or(Error::NotFound)?;
        let thread: u64 = thread.parse().map_err(|_| Error::NotFound)?;
        let comment: u64 = comment.parse().map_err(|_| Error::NotFound)?;
        Ok(format!(
            "{}/threads/{thread}/comments/{comment}?{VERSION}",
            self.pull_api(full_name, number)?
        ))
    }

    fn work_item_comment_url(&self, full_name: &str, number: u64, id: &str) -> Result<String> {
        let comment: u64 = id.parse().map_err(|_| Error::NotFound)?;
        Ok(format!(
            "{}/wit/workItems/{number}/comments/{comment}?{COMMENTS_VERSION}",
            self.project_api(full_name)?
        ))
    }

    pub(super) async fn edit_pull_comment(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        id: &str,
        body: &str,
    ) -> Result<()> {
        let _: serde_json::Value = self
            .send_json(
                Request::patch,
                token,
                self.comment_url(full_name, number, id)?,
                &json!({ "content": body }),
            )
            .await?;
        Ok(())
    }

    pub(super) async fn delete_pull_comment(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        id: &str,
    ) -> Result<()> {
        self.send(
            Request::delete(self.comment_url(full_name, number, id)?),
            token,
            "application/json",
        )
        .await?;
        Ok(())
    }

    pub(super) async fn edit_work_item_comment(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        id: &str,
        body: &str,
    ) -> Result<()> {
        // A comment keeps the format it was written in: Markdown as it
        // is, HTML as when Bonsai adds one.
        let url = self.work_item_comment_url(full_name, number, id)?;
        let comment: CommentFormat = self.get(token, url.clone()).await?;
        let markdown = comment
            .format
            .is_some_and(|f| f.eq_ignore_ascii_case("markdown"));
        let (format, text) = if markdown {
            ("markdown", body.to_owned())
        } else {
            ("html", comment_html(body))
        };
        let _: serde_json::Value = self
            .send_json(
                Request::patch,
                token,
                url.replacen('?', &format!("?format={format}&"), 1),
                &json!({ "text": text }),
            )
            .await?;
        Ok(())
    }

    pub(super) async fn delete_work_item_comment(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        id: &str,
    ) -> Result<()> {
        self.send(
            Request::delete(self.work_item_comment_url(full_name, number, id)?),
            token,
            "application/json",
        )
        .await?;
        Ok(())
    }
}

/// A pull request's completion options with what `options` chooses laid
/// over them: the strategy, the commit message and, when chosen, deleting
/// the branch (never a fork's: `fork` says the source branch is in one).
/// The rest, such as completing its work items, stays.
pub(super) fn completion_options(
    current: Option<serde_json::Value>,
    options: &MergeOptions,
    fork: bool,
) -> serde_json::Value {
    let mut completion = current
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| json!({}));
    completion["mergeStrategy"] = json!(merge_strategy(options.method));
    if options.writes_commit()
        && let Some(message) = options.full_message()
    {
        completion["mergeCommitMessage"] = json!(message);
    }
    // Set when chosen, as a pull request set to auto-complete may already
    // ask to delete it; left alone otherwise.
    if let Some(delete) = options.delete_branch {
        completion["deleteSourceBranch"] = json!(delete && !fork);
    }
    completion
}

/// Azure's name for a merge method.
pub(super) fn merge_strategy(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "noFastForward",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
    }
}

/// The format of a work item comment: `markdown` or `html`.
#[derive(Deserialize)]
struct CommentFormat {
    format: Option<String>,
}

#[derive(Deserialize)]
struct Team {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemberIdentity {
    #[serde(default)]
    id: String,
    display_name: Option<String>,
    unique_name: Option<String>,
    image_url: Option<String>,
    #[serde(default)]
    is_container: bool,
}

#[derive(Deserialize)]
struct TeamMember {
    identity: MemberIdentity,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    yaml_filename: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildDefinition {
    id: u64,
    #[serde(default)]
    name: String,
    queue_status: Option<String>,
    process: Option<Process>,
}
