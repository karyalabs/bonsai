//! Git hosting provider APIs for Bonsai (ADR 3): one [`Provider`] trait,
//! implemented for GitHub, GitLab, Bitbucket and Gitea, over an [`HttpClient`]
//! the app supplies.

mod bitbucket;
mod gitea;
mod github;
mod gitlab;
mod http;
mod oauth;
mod remote_url;
mod types;
mod web_links;

pub use bitbucket::{Bitbucket, BitbucketCredential};
pub use gitea::Gitea;
pub use github::{DeviceCode, DevicePoll, GitHub};
pub use gitlab::GitLab;
pub use http::{
    BoxFuture, HttpClient, Method, Request, Response, form_encode, multipart_file, percent_encode,
};
pub use oauth::{Pkce, Tokens};
pub use remote_url::hosted_repository;
pub use types::{
    Account, AnnotationLevel, AssetUpload, Capabilities, ChangedFile, Check, CheckState,
    CiAnnotation, CiArtifact, CiRun, Comment, DraftComment, Error, EventKind, FileChange,
    InvolvedPull, Involvement, Issue, ItemEdit, ItemKind, ItemQuery, ItemState, KeyUse, Label,
    LineComment, LineTarget, MergeMethod, Milestone, NewIssue, NewPullRequest, NewRelease,
    NewRepository, Notification, NotificationSubject, Page, Person, Provider, ProviderKind,
    PullCommit, PullRequest, REACTIONS, Reaction, Release, ReleaseAsset, ReleaseEdit,
    RemoteRepository, RepositoryQuery, Result, StateFilter, TimelineEvent, Verdict, Workflow,
    commit_title, count_lines, draft_title, reaction_emoji,
};
pub use web_links::WebRepository;
