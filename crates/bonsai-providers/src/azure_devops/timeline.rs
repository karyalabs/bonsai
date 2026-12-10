//! What happened to an Azure DevOps pull request besides comments. Azure
//! records each as a system thread: its `CodeReviewThreadType` property
//! names the kind, and the people it involves are keys into the thread's
//! `identities`.

use serde_json::Value;

use super::{AzureDevOps, IdentityRef, Thread};
use crate::{EventKind, HttpClient, Result, TimelineEvent};

/// A property of a thread, which Azure keeps as `{"$type": …, "$value": …}`,
/// as text: counts are numbers.
fn property(thread: &Thread, name: &str) -> Option<String> {
    match thread.properties.as_ref()?.get(name)?.get("$value")? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Whom the property `name` of a thread names, by display name.
fn identity(thread: &Thread, name: &str) -> Option<String> {
    let key = property(thread, name)?;
    let who: IdentityRef =
        serde_json::from_value(thread.identities.as_ref()?.get(&key)?.clone()).ok()?;
    who.display_name
        .or(who.unique_name)
        .filter(|n| !n.is_empty())
}

/// Whom a thread names: by the identity property `name`, or else by the
/// first of the display-name properties `older` holds, which is how Azure
/// DevOps Server records it.
fn person(thread: &Thread, name: &str, older: &[&str]) -> Option<String> {
    identity(thread, name).or_else(|| {
        older
            .iter()
            .filter_map(|o| property(thread, o))
            .find(|n| !n.is_empty())
    })
}

/// The event a system thread records, where it is one Bonsai shows.
fn event(thread: &Thread) -> Option<TimelineEvent> {
    let (kind, by, older) = match property(thread, "CodeReviewThreadType")?.as_str() {
        "VoteUpdate" => {
            let vote: i32 = property(thread, "CodeReviewVoteResult")?
                .trim()
                .parse()
                .ok()?;
            let kind = match vote {
                // Approved, or approved with suggestions.
                v if v > 0 => EventKind::Approved,
                // Rejected, or waiting for the author.
                v if v < 0 => EventKind::ChangesRequested,
                // A vote taken back.
                _ => return None,
            };
            (
                kind,
                "CodeReviewVotedByIdentity",
                &["CodeReviewVotedByDisplayName"][..],
            )
        }
        "StatusUpdate" => {
            let kind = match property(thread, "CodeReviewStatus")?.as_str() {
                "Completed" => EventKind::Merged,
                "Abandoned" => EventKind::Closed,
                "Active" => EventKind::Reopened,
                _ => return None,
            };
            (kind, "CodeReviewStatusUpdatedByIdentity", &[][..])
        }
        "ReviewersUpdate" => {
            let added = property(thread, "CodeReviewReviewersUpdatedNumAdded")?
                .parse::<u32>()
                .ok()?;
            if added == 0 {
                return None;
            }
            (
                EventKind::ReviewRequested(person(
                    thread,
                    "CodeReviewReviewersUpdatedAddedIdentity",
                    &["CodeReviewReviewersUpdatedAddedDisplayName"],
                )?),
                "CodeReviewReviewersUpdatedByIdentity",
                // Lower-case n, as Microsoft's sample has it.
                &[
                    "CodeReviewReviewersUpdatedByDisplayname",
                    "CodeReviewReviewersUpdatedByDisplayName",
                ][..],
            )
        }
        _ => return None,
    };
    let note = thread.comments.first();
    let created_at = note
        .map(|c| c.published_date.clone())
        .filter(|at| !at.is_empty())
        .or_else(|| thread.published_date.clone())?;
    // Without the identities or a display name, whoever the note is by,
    // unless that is the service itself.
    let actor = person(thread, by, older)
        .or_else(|| {
            note.filter(|c| !c.author.is_container).and_then(|c| {
                c.author
                    .display_name
                    .clone()
                    .or_else(|| c.author.unique_name.clone())
            })
        })
        .unwrap_or_default();
    Some(TimelineEvent {
        actor,
        created_at,
        kind,
    })
}

impl<C: HttpClient> AzureDevOps<C> {
    /// A pull request's votes, status changes and added reviewers, oldest
    /// first.
    pub(super) async fn pull_events(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Vec<TimelineEvent>> {
        let mut events: Vec<TimelineEvent> = self
            .threads(token, full_name, number)
            .await?
            .iter()
            .filter_map(event)
            .collect();
        events.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(events)
    }
}
