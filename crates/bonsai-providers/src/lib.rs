//! Git hosting provider APIs for Bonsai (ADR 3): one [`Provider`] trait,
//! implemented for GitHub, GitLab, Bitbucket, Gitea and Azure DevOps, over an [`HttpClient`]
//! the app supplies.

mod azure_devops;
mod bitbucket;
mod conditional;
mod gitea;
mod github;
mod gitlab;
mod http;
mod mini_yaml;
mod oauth;
mod pull_inbox;
mod rate_gate;
mod readiness;
mod remote_url;
mod run_inputs;
mod search;
mod token;
mod types;
mod web_links;

pub use azure_devops::AzureDevOps;
pub use bitbucket::{Bitbucket, BitbucketCredential};
pub use conditional::ConditionalClient;
pub use gitea::Gitea;
pub use github::{DeviceCode, DevicePoll, GitHub};
pub use gitlab::GitLab;
pub use http::{
    BoxFuture, FileBody, HttpClient, Method, Request, Response, TOO_LARGE, form_encode,
    form_file_name, multipart_file, percent_encode,
};
pub use oauth::{Pkce, Tokens};
pub use rate_gate::RateGate;
pub use readiness::{Bypass, ForkHead, MergeBlocker, MergeQueue, MergeReadiness, QueueEntryState};
pub use remote_url::hosted_repository;
pub use run_inputs::{
    BITBUCKET_CUSTOM, InputKind, InputValue, RunInputs, WorkflowInput, bitbucket_custom_pipelines,
    workflow_inputs,
};
pub use search::ItemSearch;
pub use token::{Expiry, Shortfall, TokenInfo, TokenKind};
/// Azure DevOps helpers for the app: its host, an account's organization
/// or a server's collection, where it lives,
/// and a repository's web page.
pub mod azure {
    pub use crate::azure_devops::{HOST, Instance, collection, organization, web_home};
}
pub use types::{
    Account, AnnotationLevel, AssetUpload, AttachTo, Capabilities, ChangedFile, ChangedFiles,
    Check, CheckState, CiAnnotation, CiArtifact, CiRun, Comment, Discussion, DraftComment, Error,
    EventKind, FileChange, FileViews, InvolvedPull, Involvement, Issue, ItemEdit, ItemKind,
    ItemQuery, ItemState, KeyUse, Label, LastReview, LineComment, LineTarget, MOST_CHANGED_FILES,
    MergeMethod, MergeOptions, Milestone, NewIssue, NewPullRequest, NewRelease, NewRepository,
    Notification, NotificationPoll, NotificationSubject, Page, PendingApproval, Person, Provider,
    ProviderKind, PullCommit, PullCommits, PullRequest, REACTIONS, RangeStart, Reaction, Release,
    ReleaseAsset, ReleaseEdit, RemoteRepository, RepositoryQuery, RepositoryScope, Result,
    ReviewState, Reviewer, ReviewerStatus, StateFilter, TimelineEvent, UNKNOWN_FORK, Verdict,
    Workflow, attachment_markdown, commit_title, count_lines, draft_title, is_image_name,
    path_on_host, reaction_emoji, url_on_host,
};
pub use web_links::WebRepository;
