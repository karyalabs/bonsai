//! The CI Runs view: the repository's latest GitHub Actions workflow runs,
//! GitLab pipelines, Bitbucket Pipelines or Gitea and Forgejo Actions runs,
//! with each run's jobs, buttons to run one again or stop it, and a Run menu
//! that starts a workflow or pipeline on the current branch, asking first
//! for the inputs its file declares (read at that branch) and, on GitLab,
//! for pipeline variables (see [`crate::run_inputs_sheet`]). A GitLab job
//! waiting to be run by hand has a Run button. A run waiting on a
//! deployment approval says for which environments, and Approve and
//! Reject send the decision with a comment (GitHub, GitLab and Azure
//! DevOps). A run's
//! artifacts can be downloaded, and a failed GitHub job's annotations open
//! their file at the line. A job's whole log opens below the run (see
//! [`crate::log_viewer`]). Read again every 20 seconds while a run is going
//! and the view shows (see [`crate::hosted::watch`]).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use crate::list_keys::{ListKeys, ListMove};
use bonsai_git::{Head, Repository};
use bonsai_providers::{
    AnnotationLevel, BITBUCKET_CUSTOM, Check, CheckState, CiAnnotation, CiArtifact, CiRun,
    PendingApproval, ProviderKind, RunInputs, Workflow,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, div, list,
    prelude::FluentBuilder as _, px,
};

use crate::{
    activity_panel::ago,
    hosted::{
        HostedEnv, check_color, check_icon, parse_time, read_session,
        rows::{Row, Rows},
        watch::{REFRESH_AFTER, Watch, epoch_now},
    },
    job_log::JobLog,
    log_viewer::LogViewer,
    releases_view::file_size,
    repository::RepositoryModel,
    run_inputs_sheet::{RunInputsEvent, RunInputsSheet, RunRequest},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        dialog::{DialogHandle, dialog, dialog_popup},
        input::{Input, InputState},
        menu::{Menu, MenuItem, MenuState},
        resizable::{PaneLimits, Resizable},
        switch::Switch,
        theme::UiTheme,
    },
};

/// How often runs are read again while one is queued or running.
const POLL: Duration = Duration::from_secs(20);

/// What shows under a run started again until the host lists it as
/// queued or running.
const RERUN_NOTE: &str = "Started again. It shows here once the host queues it.";

/// How long after the host accepts something that starts or stops a run
/// the runs are read again, each wait counted from the read before,
/// while none shows as going: 4, 12 and 28 seconds after.
const SETTLE: [Duration; 3] = [
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
];

/// The space around the detail pane's content.
const PANE_PADDING: f32 = 20.;

/// A row of the detail pane, which is one list so that it scrolls as one
/// and draws only the rows on screen: a run of a hundred jobs with a
/// thousand annotations and hundreds of artifacts costs a frame what its
/// visible rows cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailRow {
    /// The title, facts, approvals and actions, down to the heading over
    /// the jobs, and what stands in for them until they're read.
    Top,
    /// The job at this index of the run's jobs.
    Job(usize),
    /// The annotation at this index of the run's annotations, under its
    /// job.
    Annotation(usize),
    /// The heading over the artifacts, and that they're being read,
    /// couldn't be, or that there are none.
    ArtifactsHead,
    /// The artifact at this index of the run's artifacts.
    Artifact(usize),
}

/// The detail pane's row for the job at `index` of the run's jobs: the
/// job it is, by its id where there is one, so a row keeps its height as
/// jobs come and go above it.
fn job_row(index: usize, job: &Check) -> Row<DetailRow> {
    Row::new(
        DetailRow::Job(index),
        ("job", job.job.as_deref().ok_or(index)),
    )
    .stamped((&job.name, job.state == CheckState::Manual))
}

impl DetailRow {
    /// The space between this row and the one `above` it.
    fn gap_above(self, above: Option<Self>) -> f32 {
        // A job's annotations end a little above what follows them.
        let after_annotations = if matches!(above, Some(Self::Annotation(_))) {
            4.
        } else {
            0.
        };
        match (self, above) {
            (Self::Top, _) => PANE_PADDING,
            (Self::Annotation(_), Some(Self::Annotation(_))) => 1.,
            // Under their heading.
            (Self::Job(_), Some(Self::Top)) | (Self::Artifact(_), Some(Self::ArtifactsHead)) => 8.,
            (Self::Job(_) | Self::Annotation(_) | Self::Artifact(_), _) => 2. + after_annotations,
            (Self::ArtifactsHead, _) => 16. + after_annotations,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    /// Why runs can't be shown here, and what to do about it.
    Unavailable(SharedString),
    Failed(SharedString),
}

/// Whether jobs waiting to be run by hand can be started, and the one
/// being started.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Play {
    Unsupported,
    Idle,
    Starting(String),
}

/// What the CI Runs view asks the workspace to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunsEvent {
    /// Show a work tree file in Files at a line, for an annotation.
    OpenFile(PathBuf, usize),
}

/// A job of a run to open the log of, as a check on a commit names it:
/// by its id where the host says it, else by its page or its name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobPick {
    pub id: Option<String>,
    /// The check's name, which may hold the job's: Gitea's and Forgejo's
    /// read `workflow / job (event)`.
    pub name: String,
    /// The check's page, which a job's own page may be.
    pub url: Option<String>,
}

impl JobPick {
    /// The id of the job of `jobs` this names, among the ones whose log
    /// can be read. One that names a job none of them is opens no log:
    /// another job's log under a check's name would mislead. Only a pick
    /// that names nothing takes the first job that failed, as a run
    /// opens.
    fn of(&self, jobs: &[Check]) -> Option<String> {
        let readable = || jobs.iter().filter(|job| job.job.is_some());
        let page = |url: &str| -> String {
            let url = url.split(['?', '#']).next().unwrap_or(url);
            let path = url
                .split_once("://")
                .map_or(url, |(_, rest)| rest.find('/').map_or("", |at| &rest[at..]));
            path.trim_end_matches('/').to_owned()
        };
        let by_id = self
            .id
            .as_ref()
            .and_then(|id| readable().find(|job| job.job.as_ref() == Some(id)));
        // Only a page one job alone has: Azure DevOps's jobs all link
        // to their build's.
        let by_page = || {
            let wanted = page(self.url.as_deref()?);
            let mut found = readable().filter(|job| {
                !wanted.is_empty() && job.url.as_deref().map(page) == Some(wanted.clone())
            });
            let job = found.next()?;
            found.next().is_none().then_some(job)
        };
        let by_name = || {
            readable().find(|job| job.name == self.name).or_else(|| {
                // `CI / lint (push)`: the job is the part after the
                // workflow, before the event.
                let (_, rest) = self.name.split_once(" / ")?;
                let job_name = rest.rsplit_once(" (").map_or(rest, |(name, _)| name);
                readable().find(|job| job.name == job_name)
            })
        };
        let names_nothing = self.id.is_none() && self.url.is_none() && self.name.is_empty();
        by_id
            .or_else(by_page)
            .or_else(by_name)
            .or_else(|| {
                names_nothing
                    .then(|| readable().find(|job| job.state == CheckState::Failure))
                    .flatten()
            })
            .and_then(|job| job.job.clone())
    }
}

/// A run asked for from elsewhere, until it shows: see
/// [`RunsView::open_run`].
struct Wanted {
    run: u64,
    job: JobPick,
    /// Its page on the host, opened when the run isn't among the ones
    /// listed.
    url: Option<String>,
}

pub struct RunsView {
    wanted: Option<Wanted>,
    model: Entity<RepositoryModel>,
    env: HostedEnv,
    kind: Option<ProviderKind>,
    runs: Vec<CiRun>,
    status: Status,
    selected: Option<u64>,
    /// The keyboard in the list of runs.
    list_keys: ListKeys,
    /// The selected run's jobs, by its id.
    jobs: Option<(u64, Result<Vec<Check>, SharedString>)>,
    /// Shows only the current branch's runs.
    only_branch: bool,
    active: bool,
    /// What the last Re-run or Cancel said.
    notice: Option<(bool, SharedString)>,
    acting: bool,
    task: Option<Task<()>>,
    jobs_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    poll: Option<Task<()>>,
    /// When the runs are read again while one is going.
    watch: Watch,
    /// When the runs were last read, or failed to be.
    read_at: Option<std::time::Instant>,
    /// Why the runs shown couldn't be read again, when they couldn't.
    stale: Option<SharedString>,
    /// Why the selected run's jobs, artifacts or approvals shown couldn't
    /// be read again, when they couldn't.
    detail_stale: DetailStale,
    /// The job whose log is open, by run id and job id, and its lines once
    /// read.
    log: Option<(u64, String, Option<LogResult>)>,
    /// The run whose first failed job's log was opened on its own, or
    /// looked for, as its jobs were first read: not again as a poll reads
    /// them, so a log that was closed stays closed.
    auto_log: Option<u64>,
    log_task: Option<Task<()>>,
    /// The run's height above an open log.
    log_split: f32,
    /// The workflows that can be started by hand, once read, and the menu
    /// that lists them.
    workflows: Option<Vec<Workflow>>,
    workflows_menu: Option<Entity<MenuState>>,
    workflows_task: Option<Task<()>>,
    /// Reads the runs a moment after one is started, so it shows.
    started_task: Option<Task<()>>,
    /// Reads a workflow's file for its inputs before it starts.
    prepare_task: Option<Task<()>>,
    /// The form asking for a workflow's inputs, while it's open.
    inputs_sheet: Option<(Entity<RunInputsSheet>, Subscription)>,
    inputs_handle: DialogHandle,
    /// Whether jobs waiting to be run by hand can be started from here,
    /// and the one being started.
    play: Play,
    /// The selected run's artifacts, by its id.
    artifacts: Option<(u64, Result<Vec<CiArtifact>, SharedString>)>,
    artifacts_task: Option<Task<()>>,
    /// The selected run's failed jobs' annotations, by its id.
    annotations: Option<(u64, Vec<CiAnnotation>)>,
    /// The read that is going, with its run's id.
    annotations_task: Option<(u64, Task<()>)>,
    /// The artifact being downloaded, by id.
    downloading: Option<String>,
    download_task: Option<Task<()>>,
    /// The deployments the selected run waits on someone to approve, by
    /// its id.
    approvals: Option<(u64, Result<Vec<PendingApproval>, SharedString>)>,
    approvals_task: Option<Task<()>>,
    /// The comment sent with an approval or rejection; made on the first
    /// render, which has a window.
    approval_comment: Option<Entity<InputState>>,
    /// An approval (`true`) or rejection being sent.
    reviewing: Option<bool>,
    /// The detail pane's rows, for the run they're of.
    detail_list: Rows<u64>,
}

impl EventEmitter<RunsEvent> for RunsView {}

/// Why each of a run's parts shown couldn't be read again, by the run's
/// id: they stay, as they were last read, under "Not updated".
#[derive(Default)]
struct DetailStale {
    jobs: Option<(u64, SharedString)>,
    artifacts: Option<(u64, SharedString)>,
    approvals: Option<(u64, SharedString)>,
}

impl DetailStale {
    /// What a read of run `id`'s part leaves to say: why it failed when
    /// the part was `shown` before and stays; nothing once it worked, or
    /// when the failure shows in its place.
    fn after<T>(
        id: u64,
        result: &Result<T, bonsai_providers::Error>,
        shown: bool,
    ) -> Option<(u64, SharedString)> {
        match result {
            Err(error) if shown => Some((id, error.to_string().into())),
            _ => None,
        }
    }

    /// Why a part of run `id` wasn't updated, if one wasn't.
    fn why(&self, id: u64) -> Option<&str> {
        [&self.jobs, &self.artifacts, &self.approvals]
            .into_iter()
            .flatten()
            .find(|(run, _)| *run == id)
            .map(|(_, why)| why.as_ref())
    }
}

/// A job log once read, or why it couldn't be.
type LogResult = Result<Entity<LogViewer>, SharedString>;

impl RunsView {
    #[must_use]
    pub fn new(model: Entity<RepositoryModel>, env: HostedEnv) -> Self {
        Self {
            model,
            env,
            kind: None,
            runs: Vec::new(),
            status: Status::Loading,
            selected: None,
            list_keys: ListKeys::default(),
            jobs: None,
            wanted: None,
            only_branch: false,
            active: false,
            notice: None,
            acting: false,
            task: None,
            jobs_task: None,
            action_task: None,
            poll: None,
            watch: Watch::default(),
            read_at: None,
            stale: None,
            detail_stale: DetailStale::default(),
            log: None,
            auto_log: None,
            log_task: None,
            log_split: 440.,
            workflows: None,
            workflows_menu: None,
            workflows_task: None,
            started_task: None,
            prepare_task: None,
            inputs_sheet: None,
            inputs_handle: DialogHandle::new(false),
            play: Play::Unsupported,
            artifacts: None,
            artifacts_task: None,
            annotations: None,
            annotations_task: None,
            downloading: None,
            download_task: None,
            approvals: None,
            approvals_task: None,
            approval_comment: None,
            reviewing: None,
            detail_list: Rows::new(),
        }
    }

    /// Shown: reads the runs.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        match self.watch.held(cx.background_executor().now()) {
            // A read that failed said to wait: what's left of it, rather
            // than asking again at once, as a rate limit would refuse.
            Some(left) => self.poll_in(left, cx),
            None => self.load(cx),
        }
    }

    /// Whether the view shows, and so reads its runs.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The window came to the front or went behind others: runs that
    /// were going when reads stopped are read now.
    pub fn set_in_front(&mut self, in_front: bool, cx: &mut Context<Self>) {
        if self.watch.set_in_front(in_front) && self.active {
            self.load(cx);
        }
    }

    /// Back at the window: reads the runs again once the last read is a
    /// minute old, as Pull Requests does. While a run is going they're
    /// read every 20 seconds anyway; this is for the run that started
    /// meanwhile, which showed only once the section was chosen again.
    pub fn window_activated(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if !self.active
            || self.task.is_some()
            // Never read: there's no account, or the host has no runs.
            || self
                .read_at
                .is_none_or(|at| now.saturating_duration_since(at) < REFRESH_AFTER)
            // A read that failed said to wait.
            || self.watch.held(now).is_some()
        {
            return;
        }
        self.load(cx);
    }

    /// Why the runs shown, or the selected run's jobs, artifacts or
    /// approvals, couldn't be read again, when they couldn't: they stay,
    /// as they were last read.
    #[must_use]
    pub fn stale(&self) -> Option<&str> {
        self.stale
            .as_deref()
            .or_else(|| self.detail_stale.why(self.selected?))
    }

    /// Hidden: stops reading them every 20 seconds.
    pub fn deactivate(&mut self) {
        self.active = false;
        self.poll = None;
    }

    #[must_use]
    pub fn runs(&self) -> &[CiRun] {
        &self.runs
    }

    #[must_use]
    pub fn selected(&self) -> Option<&CiRun> {
        let id = self.selected?;
        self.runs.iter().find(|run| run.id == id)
    }

    /// The selected run's jobs, once read.
    #[must_use]
    pub fn jobs(&self) -> Option<&[Check]> {
        match &self.jobs {
            Some((id, Ok(jobs))) if Some(*id) == self.selected => Some(jobs),
            _ => None,
        }
    }

    /// The selected run's artifacts, once read.
    #[must_use]
    pub fn artifacts(&self) -> Option<&[CiArtifact]> {
        match &self.artifacts {
            Some((id, Ok(artifacts))) if Some(*id) == self.selected => Some(artifacts),
            _ => None,
        }
    }

    /// The selected run's failed jobs' annotations, once read.
    #[must_use]
    pub fn annotations(&self) -> &[CiAnnotation] {
        match &self.annotations {
            Some((id, annotations)) if Some(*id) == self.selected => annotations,
            _ => &[],
        }
    }

    /// The deployments the selected run waits on someone to approve, once
    /// read.
    #[must_use]
    pub fn pending_approvals(&self) -> &[PendingApproval] {
        match &self.approvals {
            Some((id, Ok(approvals))) if Some(*id) == self.selected => approvals,
            _ => &[],
        }
    }

    /// Whether an approval (`Some(true)`) or rejection is being sent.
    #[must_use]
    pub fn reviewing(&self) -> Option<bool> {
        self.reviewing
    }

    #[must_use]
    pub fn approval_comment(&self) -> Option<&Entity<InputState>> {
        self.approval_comment.as_ref()
    }

    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|(_, text)| text.as_ref())
    }

    #[must_use]
    pub fn unavailable(&self) -> Option<&str> {
        match &self.status {
            Status::Unavailable(why) | Status::Failed(why) => Some(why),
            _ => None,
        }
    }

    fn branch(&self, cx: &App) -> Option<String> {
        match self.model.read(cx).snapshot().map(|s| &s.head) {
            Some(Head::Branch { name, .. }) => Some(name.clone()),
            _ => None,
        }
    }

    pub fn set_only_branch(&mut self, only: bool, cx: &mut Context<Self>) {
        self.only_branch = only;
        self.stale = None;
        self.detail_stale = DetailStale::default();
        self.runs.clear();
        self.selected = None;
        self.jobs = None;
        self.status = Status::Loading;
        self.load(cx);
        cx.notify();
    }

    /// Reads the latest runs.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            self.status = Status::Unavailable(
                "Connect an account for this repository's host in Accounts to see its CI runs."
                    .into(),
            );
            cx.notify();
            return;
        };
        self.kind = Some(provider.kind());
        if !provider.can_play_jobs() {
            self.play = Play::Unsupported;
        } else if self.play == Play::Unsupported {
            self.play = Play::Idle;
        }
        if !provider.can_list_runs() {
            self.status = Status::Unavailable(
                format!(
                    "Bonsai reads CI runs from GitHub Actions, GitLab pipelines, Bitbucket Pipelines and Gitea and Forgejo Actions, not {} yet.",
                    provider.kind().name()
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self.workflows.is_none() && self.workflows_task.is_none() && provider.can_start_runs() {
            self.load_workflows(cx);
        }
        let branch = if self.only_branch {
            self.branch(cx)
        } else {
            None
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_runs(&api, &full_name, branch.as_deref()).await;
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                this.read_at = Some(cx.background_executor().now());
                match result {
                    Ok(runs) => {
                        this.watch.succeeded();
                        this.stale = None;
                        this.runs = runs;
                        this.status = Status::Ready;
                        this.settle_wanted(cx);
                        if this.selected().is_none() {
                            this.selected = this.runs.first().map(|run| run.id);
                        }
                        // The run started again is queued or running now:
                        // the note that it will be has had its say.
                        if this
                            .notice
                            .as_ref()
                            .is_some_and(|(_, note)| note == RERUN_NOTE)
                            && this
                                .selected()
                                .is_some_and(|run| run.state == CheckState::Pending)
                        {
                            this.notice = None;
                        }
                        this.load_jobs(cx);
                        this.schedule_poll(cx);
                    }
                    // A read that failed is tried again later, whether
                    // or not a run is going, where that can help: a
                    // moment offline mustn't end the watch, nor leave
                    // the failure up until the section is chosen again.
                    Err(error) => {
                        let why: SharedString = error.to_string().into();
                        // The runs shown stay, and say they weren't
                        // updated.
                        if this.status == Status::Ready && !this.runs.is_empty() {
                            this.stale = Some(why);
                        } else {
                            this.status = Status::Failed(why);
                        }
                        if this.watch.failed(
                            &error,
                            POLL,
                            epoch_now(),
                            cx.background_executor().now(),
                        ) && this.active
                        {
                            let wait = this.watch.wait(POLL);
                            this.poll_in(wait, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The workflows that can be started by hand, once read.
    #[must_use]
    pub fn workflows(&self) -> &[Workflow] {
        self.workflows.as_deref().unwrap_or_default()
    }

    /// Reads which workflows can be started by hand. A workflow whose file
    /// is in the work tree is offered only when it allows that. On
    /// Bitbucket, each custom pipeline in the branch's
    /// `bitbucket-pipelines.yml` is offered too.
    fn load_workflows(&mut self, cx: &mut Context<Self>) {
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        let repository = self.model.read(cx).repository().clone();
        let branch = self.branch(cx);
        let kind = provider.kind();
        // GitHub, Gitea and Forgejo list every workflow, not only those
        // that can be started by hand.
        let check_files = matches!(kind, ProviderKind::GitHub | ProviderKind::Gitea);
        self.workflows_task = Some(cx.spawn(async move |this, cx| {
            let listed = provider
                .workflows(&api, &full_name)
                .await
                .unwrap_or_default();
            let workflows = cx
                .background_spawn(async move {
                    let mut workflows: Vec<Workflow> = listed
                        .into_iter()
                        .filter(|w| {
                            !check_files
                                || workflow_file(&repository, branch.as_deref(), &w.path)
                                    .is_none_or(|text| text.contains("workflow_dispatch"))
                        })
                        .collect();
                    if kind == ProviderKind::Bitbucket {
                        let path = "bitbucket-pipelines.yml";
                        let text = workflow_file(&repository, branch.as_deref(), path);
                        workflows.extend(
                            bonsai_providers::bitbucket_custom_pipelines(
                                text.as_deref().unwrap_or_default(),
                            )
                            .into_iter()
                            .map(|name| Workflow {
                                id: format!("{BITBUCKET_CUSTOM}{name}"),
                                name,
                                path: path.to_owned(),
                            }),
                        );
                    }
                    workflows
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.workflows_task = None;
                let weak = cx.entity().downgrade();
                let items: Vec<MenuItem> =
                    std::iter::once(MenuItem::label("runs.start.heading", "Run on This Branch"))
                        .chain(workflows.iter().enumerate().map(|(index, workflow)| {
                            let weak = weak.clone();
                            let workflow = workflow.clone();
                            let description = if workflow.id.starts_with(BITBUCKET_CUSTOM) {
                                format!("Custom pipeline in {}", workflow.path)
                            } else {
                                workflow.path.clone()
                            };
                            MenuItem::new(("runs.start", index), workflow.name.clone())
                                .description(description)
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.start(&workflow, window, cx);
                                    });
                                })
                        }))
                        .collect();
                this.workflows_menu = Some(gpui_kit::AppContext::new(cx, |cx| {
                    MenuState::new(items, cx).width(px(280.))
                }));
                this.workflows = Some(workflows);
                cx.notify();
            });
        }));
    }

    /// Starts a workflow on the current branch: first asks for the inputs
    /// its file declares at that branch, or for variables on hosts that
    /// take them, and starts it at once when there's nothing to ask.
    pub fn start(&mut self, workflow: &Workflow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(branch) = self.branch(cx) else {
            self.notice = Some((false, "Check out a branch to run CI on it.".into()));
            cx.notify();
            return;
        };
        let Some((_, _, provider)) = read_session(self.model.read(cx).snapshot(), &self.env) else {
            return;
        };
        let kind = provider.kind();
        let variables = provider.can_set_run_variables();
        let repository = self.model.read(cx).repository().clone();
        let workflow = workflow.clone();
        self.prepare_task = Some(cx.spawn_in(window, async move |this, cx| {
            let (path, id, on) = (workflow.path.clone(), workflow.id.clone(), branch.clone());
            let inputs = cx
                .background_spawn(async move {
                    workflow_file(&repository, Some(&on), &path).map_or_else(Vec::new, |text| {
                        bonsai_providers::workflow_inputs(kind, &id, &text)
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.prepare_task = None;
                if inputs.is_empty() && !variables {
                    this.start_with(&workflow.id, &workflow.name, RunInputs::default(), cx);
                } else {
                    this.ask_inputs(
                        RunRequest {
                            workflow: workflow.id,
                            name: workflow.name,
                            branch,
                            inputs,
                            variables,
                        },
                        window,
                        cx,
                    );
                }
            });
        }));
    }

    /// Opens the form for a workflow's inputs; Run starts it with them.
    fn ask_inputs(&mut self, request: RunRequest, window: &mut Window, cx: &mut Context<Self>) {
        let (workflow, name) = (request.workflow.clone(), request.name.clone());
        let sheet = cx.new(|cx| RunInputsSheet::new(request, window, cx));
        let events = cx.subscribe_in(
            &sheet,
            window,
            move |this, _, event: &RunInputsEvent, window, cx| {
                if let RunInputsEvent::Start(inputs) = event {
                    this.start_with(&workflow, &name, inputs.clone(), cx);
                }
                this.close_inputs(window, cx);
            },
        );
        self.inputs_sheet = Some((sheet, events));
        self.inputs_handle.open(window, cx);
        cx.notify();
    }

    fn close_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs_handle.close(window, cx);
        self.inputs_sheet = None;
        cx.notify();
    }

    /// The open form for a workflow's inputs.
    #[must_use]
    pub fn inputs_sheet(&self) -> Option<&Entity<RunInputsSheet>> {
        self.inputs_sheet.as_ref().map(|(sheet, _)| sheet)
    }

    fn render_inputs(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = dialog_popup("runs.inputs.popup", "Run Workflow", cx)
            .max_w(px(520.))
            .when_some(self.inputs_sheet().cloned(), gpui_kit::ParentElement::child);
        let this = cx.entity().downgrade();
        dialog("runs.inputs", &self.inputs_handle, popup, window, cx).on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.inputs_sheet = None;
                cx.notify();
            });
            true
        })
    }

    /// Starts a workflow on the current branch with `inputs`.
    pub fn start_with(
        &mut self,
        workflow: &str,
        name: &str,
        inputs: RunInputs,
        cx: &mut Context<Self>,
    ) {
        let Some(branch) = self.branch(cx) else {
            self.notice = Some((false, "Check out a branch to run CI on it.".into()));
            cx.notify();
            return;
        };
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        let workflow = workflow.to_owned();
        let name = name.to_owned();
        self.acting = true;
        self.notice = None;
        cx.notify();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = provider
                .start_run(&api, &full_name, &workflow, &branch, &inputs)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.acting = false;
                this.action_task = None;
                match result {
                    Ok(()) => {
                        this.notice = Some((
                            true,
                            format!(
                                "Started {name} on {branch}. It shows here once the host queues it."
                            )
                            .into(),
                        ));
                        this.read_until_queued(cx);
                    }
                    Err(error) => {
                        this.notice =
                            Some((false, format!("Couldn't start {name}: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Reads the runs now that the host has accepted a run, a run started
    /// again, a job started by hand or a cancel, and again [`SETTLE`]
    /// later: a host queues or stops a run a moment after it accepts,
    /// and until it has, the runs read as they were, with none going, so
    /// nothing else would read them again. Once one is going, the usual
    /// watch reads on.
    fn read_until_queued(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
        self.started_task = Some(cx.spawn(async move |this, cx| {
            for (nth, wait) in SETTLE.into_iter().enumerate() {
                cx.background_executor().timer(wait).await;
                let read = this.update(cx, |this, cx| {
                    // The first is read whatever shows: a cancel leaves
                    // its run going until the host stops it.
                    let read = this.active && (nth == 0 || this.poll.is_none());
                    // Not while the host said to wait, nor over a read
                    // still on its way, which it would start again.
                    let waits = this.watch.held(cx.background_executor().now()).is_some()
                        || this.task.is_some();
                    if read && !waits {
                        this.load(cx);
                    }
                    read
                });
                if !read.unwrap_or(false) {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| this.started_task = None);
        }));
    }

    /// Reads the runs again in 20 seconds while one is going and the view
    /// is shown: later after reads that failed, and not once the window
    /// has long been behind others (see [`Watch`]).
    fn schedule_poll(&mut self, cx: &mut Context<Self>) {
        let going = self.runs.iter().any(|run| run.state == CheckState::Pending);
        if !going || !self.active {
            self.poll = None;
            return;
        }
        let wait = self.watch.wait(POLL);
        self.poll_in(wait, cx);
    }

    /// Reads the runs in `wait`, while the view shows.
    fn poll_in(&mut self, wait: Duration, cx: &mut Context<Self>) {
        self.poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.poll = None;
                if this.active && this.watch.due(wait) {
                    this.load(cx);
                }
            });
        }));
    }

    /// Moves the selection through the runs as a key in the list asks,
    /// and scrolls its row into view. While the key is `held` the runs
    /// passed aren't read from the host: only the one it rests on.
    pub(crate) fn move_selection(&mut self, to: ListMove, held: bool, cx: &mut Context<Self>) {
        let current = self
            .selected
            .and_then(|id| self.runs.iter().position(|run| run.id == id));
        let Some(at) = to.from(current, self.runs.len()) else {
            return;
        };
        let id = self.runs[at].id;
        self.list_keys.reveal(at);
        if !held {
            self.select(id, cx);
        } else if self.selected != Some(id) {
            self.selected = Some(id);
            self.notice = None;
            self.approval_comment = None;
            self.list_keys.settle(cx, |this, cx| {
                this.list_keys.settled();
                this.load_jobs(cx);
                cx.notify();
            });
            cx.notify();
        }
    }

    /// How far the list of runs is scrolled down.
    #[cfg(test)]
    pub(crate) fn list_scrolled(&self) -> f32 {
        self.list_keys.scrolled()
    }

    /// Whether the keyboard is on the list.
    pub(crate) fn list_focused(&self, window: &Window) -> bool {
        self.list_keys.is_focused(window)
    }

    /// Gives the list of runs the keyboard, so the arrow keys move
    /// through it.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_keys.focus(window, cx);
    }

    pub fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        // One a held key stopped on still waits to be read.
        if self.selected == Some(id) && !self.list_keys.settling() {
            return;
        }
        self.list_keys.settled();
        self.selected = Some(id);
        self.notice = None;
        // A comment written for another run's deployment isn't this one's.
        self.approval_comment = None;
        self.load_jobs(cx);
        cx.notify();
    }

    /// Shows run `id` with the log of `job`, as a check elsewhere names
    /// it: a pull request's check opens here. The runs are read again
    /// when they don't hold it, on every branch; one they still don't
    /// hold (older than the ones listed) opens at `url` on the host, and
    /// a line says so.
    pub fn open_run(&mut self, id: u64, job: JobPick, url: Option<String>, cx: &mut Context<Self>) {
        let listed = self.runs.iter().any(|run| run.id == id);
        self.wanted = Some(Wanted { run: id, job, url });
        if listed {
            self.settle_wanted(cx);
            if self.jobs().is_some() {
                self.open_wanted_job(cx);
            } else {
                self.load_jobs(cx);
            }
        } else {
            // It may be on another branch than the one shown, or newer
            // than the runs last read.
            self.only_branch = false;
            self.load(cx);
        }
        cx.notify();
    }

    /// Selects the run asked for once the runs read hold it; one they
    /// don't hold opens on the host instead.
    fn settle_wanted(&mut self, cx: &mut Context<Self>) {
        let Some(wanted) = &self.wanted else {
            return;
        };
        let id = wanted.run;
        if self.runs.iter().any(|run| run.id == id) {
            if self.selected != Some(id) {
                self.list_keys.settled();
                self.selected = Some(id);
                self.notice = None;
                self.approval_comment = None;
            }
            return;
        }
        let url = self.wanted.take().and_then(|wanted| wanted.url);
        self.notice = Some((
            false,
            if url.is_some() {
                "That run isn't among the latest runs listed here, so it opened in the browser."
            } else {
                "That run isn't among the latest runs listed here."
            }
            .into(),
        ));
        if let Some(url) = url {
            cx.open_url(&url);
        }
    }

    /// Opens the log of the job asked for with the selected run, now
    /// that its jobs are read.
    fn open_wanted_job(&mut self, cx: &mut Context<Self>) {
        let Some(wanted) = self.wanted.take() else {
            return;
        };
        if self.selected != Some(wanted.run) {
            return;
        }
        self.auto_log = Some(wanted.run);
        let Some(job) = self.jobs().and_then(|jobs| wanted.job.of(jobs)) else {
            return;
        };
        let open = self
            .log
            .as_ref()
            .is_some_and(|(run, open, _)| *run == wanted.run && *open == job);
        if !open {
            self.toggle_log(job, cx);
        }
    }

    fn load_jobs(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            self.jobs = None;
            return;
        };
        self.load_artifacts(id, cx);
        self.load_annotations(id, cx);
        self.load_approvals(id, cx);
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        self.jobs_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_run_jobs(&api, &full_name, id).await;
            let _ = this.update(cx, |this, cx| {
                this.jobs_task = None;
                // Jobs already shown stay when reading them again fails,
                // and say they weren't updated.
                let shown = matches!(&this.jobs, Some((run, Ok(_))) if *run == id);
                this.detail_stale.jobs = DetailStale::after(id, &result, shown);
                if result.is_ok() || !shown {
                    this.jobs = Some((id, result.map_err(|e| e.to_string().into())));
                }
                // Open the first failed job's log as the run's jobs are
                // first read, unless one is open.
                let first = this.jobs().is_some() && this.auto_log != Some(id);
                if first {
                    this.auto_log = Some(id);
                }
                // The job a check asked for, rather than the first that
                // failed.
                if this.jobs().is_some() && this.wanted.as_ref().is_some_and(|w| w.run == id) {
                    this.open_wanted_job(cx);
                } else if first
                    && this.log.as_ref().is_none_or(|(run, ..)| *run != id)
                    && let Some(job) = this.jobs().and_then(|jobs| {
                        jobs.iter()
                            .find(|job| job.state == CheckState::Failure)
                            .and_then(|job| job.job.clone())
                    })
                {
                    this.toggle_log(job, cx);
                }
                cx.notify();
            });
        }));
    }

    /// Reads which deployments a run that hasn't finished waits on someone
    /// to approve, where the host has approvals.
    fn load_approvals(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        let waiting = self.selected().is_some_and(|run| {
            run.awaiting_approval || matches!(run.state, CheckState::Pending | CheckState::Manual)
        });
        if !provider.can_approve_deployments() || !waiting {
            self.approvals = None;
            self.approvals_task = None;
            self.detail_stale.approvals = None;
            return;
        }
        self.approvals_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.pending_approvals(&api, &full_name, id).await;
            let _ = this.update(cx, |this, cx| {
                this.approvals_task = None;
                // Approvals already shown stay when reading them again
                // fails, and say they weren't updated.
                let shown = matches!(&this.approvals, Some((run, Ok(_))) if *run == id);
                if this.selected == Some(id) {
                    this.detail_stale.approvals = DetailStale::after(id, &result, shown);
                }
                if this.selected == Some(id) && (result.is_ok() || !shown) {
                    this.approvals = Some((id, result.map_err(|e| e.to_string().into())));
                }
                cx.notify();
            });
        }));
    }

    /// Approves or rejects every deployment the selected run waits on that
    /// this account may decide, with `comment`.
    pub fn review_deployments(&mut self, approve: bool, comment: String, cx: &mut Context<Self>) {
        let approvals: Vec<PendingApproval> = self
            .pending_approvals()
            .iter()
            .filter(|a| a.can_approve != Some(false))
            .cloned()
            .collect();
        // One decision at a time: a second click while one is being sent
        // mustn't send it again.
        if approvals.is_empty() || self.acting || self.reviewing.is_some() {
            return;
        }
        // What is being read was read before this decision.
        self.approvals_task = None;
        let gitlab = self.kind == Some(ProviderKind::GitLab);
        let done = match (approve, gitlab) {
            // GitLab leaves a manual deploy job waiting for its Run.
            (true, true) => "Approved. A deploy job that waits to be run by hand still needs Run.",
            (true, false) => "Approved. The deployment starts in a moment.",
            (false, _) => "Rejected. The run won't deploy there.",
        };
        self.act(
            move |provider, api, full_name, id| {
                Box::pin(async move {
                    provider
                        .review_deployments(api, full_name, id, &approvals, approve, &comment)
                        .await
                })
            },
            done,
            cx,
        );
        // Only when it was sent: without an account nothing is.
        if self.acting {
            self.reviewing = Some(approve);
        }
    }

    /// Reads a run's artifacts, unless they're read and the run is done.
    fn load_artifacts(&mut self, id: u64, cx: &mut Context<Self>) {
        let pending = self
            .selected()
            .is_some_and(|run| run.state == CheckState::Pending);
        // A failed read is tried again, also one that left those shown.
        if !pending
            && self.detail_stale.artifacts.is_none()
            && matches!(&self.artifacts, Some((run, Ok(_))) if *run == id)
        {
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        if !provider.can_list_artifacts() {
            self.artifacts = None;
            self.detail_stale.artifacts = None;
            return;
        }
        self.artifacts_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_artifacts(&api, &full_name, id).await;
            let _ = this.update(cx, |this, cx| {
                this.artifacts_task = None;
                // Artifacts already shown stay when reading them again
                // fails, and say they weren't updated.
                let shown = matches!(&this.artifacts, Some((run, Ok(_))) if *run == id);
                this.detail_stale.artifacts = DetailStale::after(id, &result, shown);
                if result.is_ok() || !shown {
                    this.artifacts = Some((id, result.map_err(|e| e.to_string().into())));
                }
                cx.notify();
            });
        }));
    }

    /// Reads the annotations on a failed run's jobs, once it's done.
    fn load_annotations(&mut self, id: u64, cx: &mut Context<Self>) {
        let failed = self
            .selected()
            .is_some_and(|run| run.state == CheckState::Failure);
        // Read once a run: not again while that read is going, which a
        // refresh would otherwise start over.
        if !failed
            || self.annotations.as_ref().is_some_and(|(run, _)| *run == id)
            || self
                .annotations_task
                .as_ref()
                .is_some_and(|(run, _)| *run == id)
        {
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        if !provider.can_read_annotations() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            // Annotations add to the log, which is there either way, so a
            // failure to read them shows nothing.
            let annotations = provider
                .ci_annotations(&api, &full_name, id)
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.annotations_task = None;
                this.annotations = Some((id, annotations));
                cx.notify();
            });
        });
        self.annotations_task = Some((id, task));
    }

    /// Shows an annotation's file in Files at its line, or copies
    /// `path:line` when the file isn't in the work tree.
    pub fn open_annotation(&mut self, path: &str, line: u32, cx: &mut Context<Self>) {
        let relative = Path::new(path);
        let in_tree = relative.is_relative()
            && !relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            && self
                .model
                .read(cx)
                .repository()
                .work_dir()
                .is_some_and(|root| root.join(relative).is_file());
        if in_tree {
            cx.emit(RunsEvent::OpenFile(
                relative.to_path_buf(),
                usize::try_from(line.max(1)).unwrap_or(1),
            ));
            return;
        }
        let text = if line > 0 {
            format!("{path}:{line}")
        } else {
            path.to_owned()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.notice = Some((
            true,
            format!("{path} isn't in the work tree, so Bonsai copied {text}.").into(),
        ));
        cx.notify();
    }

    /// Asks where to save an artifact, in Downloads to start with, then
    /// downloads it there and shows it in Finder.
    pub fn download(&mut self, artifact: CiArtifact, cx: &mut Context<Self>) {
        if self.downloading.is_some() {
            return;
        }
        let directory = downloads_dir();
        let path = cx.prompt_for_new_path(&directory, Some(&artifact.file_name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.download_to(artifact, path, cx));
        })
        .detach();
    }

    /// Downloads an artifact to `path`, then shows it in Finder.
    pub fn download_to(&mut self, artifact: CiArtifact, path: PathBuf, cx: &mut Context<Self>) {
        // One at a time: another may have started while the panel was open.
        if self.downloading.is_some() {
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        self.downloading = Some(artifact.id.clone());
        self.notice = None;
        cx.notify();
        self.download_task = Some(cx.spawn(async move |this, cx| {
            let result = provider
                .download_ci_artifact(&api, &full_name, &artifact, &path)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.downloading = None;
                this.download_task = None;
                this.notice = Some(match result {
                    Ok(()) => {
                        cx.reveal_path(&path);
                        (
                            true,
                            format!("Downloaded {} to {}.", artifact.name, path.display()).into(),
                        )
                    }
                    Err(error) => (
                        false,
                        format!("Couldn't download {}: {error}", artifact.name).into(),
                    ),
                });
                cx.notify();
            });
        }));
    }

    /// Opens a job's log in the selected run, or closes it if it's open.
    pub fn toggle_log(&mut self, job: String, cx: &mut Context<Self>) {
        let Some(run) = self.selected else {
            return;
        };
        if self
            .log
            .as_ref()
            .is_some_and(|(r, j, _)| *r == run && *j == job)
        {
            self.log = None;
            self.log_task = None;
            cx.notify();
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        let file_name = self.log_file_name(&job);
        self.log = Some((run, job.clone(), None));
        self.log_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_job_log(&api, &full_name, run, &job).await;
            // Read once, off the main thread: a log can be tens of MB.
            let log = cx
                .background_executor()
                .spawn(async move { result.map(|text| Arc::new(JobLog::parse(&text))) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.log_task = None;
                if let Some((r, j, slot)) = &mut this.log
                    && *r == run
                    && *j == job
                {
                    *slot = Some(match log {
                        Ok(log) => Ok(cx.new(|cx| LogViewer::new(log, file_name, cx))),
                        Err(error) => Err(error.to_string().into()),
                    });
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The name Save Log… offers for a job's log: the run's and the job's
    /// names, made safe for a file name.
    fn log_file_name(&self, job: &str) -> String {
        let job_name = self
            .jobs()
            .and_then(|jobs| jobs.iter().find(|j| j.job.as_deref() == Some(job)))
            .map_or_else(|| job.to_owned(), |j| j.name.clone());
        let run = self.selected().map_or_default(|run| run.name.clone());
        let name = if run.is_empty() {
            job_name
        } else {
            format!("{run} - {job_name}")
        };
        let safe: String = name
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
                c if c.is_control() => '-',
                c => c,
            })
            .collect();
        // No leading dot, which would hide the file (a workflow with no
        // name is called by its path, `.github/workflows/…`), and short
        // enough for a file name.
        let mut safe = safe.trim().trim_start_matches('.').trim_start();
        let mut end = safe.len().min(200);
        while !safe.is_char_boundary(end) {
            end -= 1;
        }
        safe = safe[..end].trim_end();
        format!("{}.log", if safe.is_empty() { "job" } else { safe })
    }

    /// The open log's job id and its viewer, once read.
    #[must_use]
    pub fn open_log(&self) -> Option<(&str, Option<&Entity<LogViewer>>)> {
        let (run, job, log) = self.log.as_ref()?;
        (Some(*run) == self.selected)
            .then(|| (job.as_str(), log.as_ref().and_then(|log| log.as_ref().ok())))
    }

    /// Opens Find in the open log, for ⌘F.
    pub fn find_in_log(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((_, Some(viewer))) = self.open_log() else {
            return false;
        };
        let viewer = viewer.clone();
        viewer.update(cx, |viewer, cx| viewer.open_find(window, cx));
        true
    }

    /// Runs the selected run again: only its failed jobs, or all of them.
    pub fn rerun(&mut self, failed_only: bool, cx: &mut Context<Self>) {
        self.act(
            move |provider, api, full_name, id| {
                provider.rerun_ci_run(api, full_name, id, failed_only)
            },
            RERUN_NOTE,
            cx,
        );
    }

    /// Starts a job of the selected run that waits to be run by hand.
    pub fn play(&mut self, job: String, cx: &mut Context<Self>) {
        self.play = Play::Starting(job.clone());
        self.act(
            move |provider, api, full_name, _| {
                Box::pin(async move { provider.play_ci_job(api, full_name, &job).await })
            },
            "Started. The job shows as running in a moment.",
            cx,
        );
    }

    /// The job being started by hand, by id.
    #[must_use]
    pub fn playing(&self) -> Option<&str> {
        match &self.play {
            Play::Starting(job) => Some(job),
            _ => None,
        }
    }

    /// Stops the selected run.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.act(
            |provider, api, full_name, id| provider.cancel_ci_run(api, full_name, id),
            "Cancelling. The host stops its jobs in a moment.",
            cx,
        );
    }

    fn act(
        &mut self,
        call: impl for<'a> FnOnce(
            &'a dyn bonsai_providers::Provider,
            &'a str,
            &'a str,
            u64,
        )
            -> bonsai_providers::BoxFuture<'a, bonsai_providers::Result<()>>
        + 'static,
        done: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.selected else {
            return;
        };
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        self.acting = true;
        self.notice = None;
        cx.notify();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = call(provider.as_ref(), &api, &full_name, id).await;
            let _ = this.update(cx, |this, cx| {
                this.acting = false;
                this.action_task = None;
                if matches!(this.play, Play::Starting(_)) {
                    this.play = Play::Idle;
                }
                let reviewed = this.reviewing.take().is_some();
                match result {
                    Ok(()) => {
                        if reviewed {
                            // Decided: nothing read before it is shown
                            // again, and its comment isn't sent twice.
                            this.approvals = None;
                            this.approvals_task = None;
                            this.approval_comment = None;
                        }
                        this.notice = Some((true, done.into()));
                        this.read_until_queued(cx);
                    }
                    Err(error) => {
                        this.notice = Some((false, error.to_string().into()));
                        // Some of them may have been decided, or someone
                        // else decided meanwhile: read what still waits.
                        if reviewed && this.selected == Some(id) {
                            this.load_approvals(id, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    fn placeholder(icon: LucideIcon, title: &str, detail: &str, cx: &App) -> AnyElement {
        let c = &UiTheme::read(cx).colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .px(px(24.))
            .py(px(48.))
            .child(lucide(icon).size(px(22.)).text_color(c.muted_foreground))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .max_w(px(320.))
                    .text_center()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(detail.to_owned()),
            )
            .into_any_element()
    }

    /// The selected run, its jobs and what can be done with it. The pane
    /// is one list, so only the rows on screen are built and laid out:
    /// see [`DetailRow`].
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let this = view.read(cx);
        let Some(run) = this.selected() else {
            return Self::placeholder(
                LucideIcon::Workflow,
                "No run selected",
                "Pick a run to see its jobs.",
                cx,
            );
        };
        let id = run.id;
        let rows = this.detail_rows(cx);
        let state = this.detail_list.show(id, &rows);
        let rows: Rc<Vec<DetailRow>> = Rc::new(rows.into_iter().map(|row| row.row).collect());
        let last = rows.len().saturating_sub(1);
        let row_view = view.clone();
        let body = list(state, move |ix, _, cx| {
            let Some(&row) = rows.get(ix) else {
                return div().into_any_element();
            };
            let above = ix.checked_sub(1).and_then(|above| rows.get(above)).copied();
            div()
                .w_full()
                .max_w(px(760.))
                .px(px(PANE_PADDING))
                .pt(px(row.gap_above(above)))
                .when(ix == last, |this| this.pb(px(PANE_PADDING)))
                .children(Self::render_detail_row(&row_view, id, row, cx))
                .into_any_element()
        })
        .size_full();
        let page = div().id("runs.detail").w_full().child(body);
        // The open log, below the run: its list scrolls on its own, so
        // it isn't inside the page's scrolling.
        let log_panel = this
            .log
            .as_ref()
            .filter(|(r, ..)| *r == id)
            .map(|(_, job, log)| {
                let name = this
                    .jobs()
                    .and_then(|jobs| jobs.iter().find(|j| j.job.as_ref() == Some(job)))
                    .map_or_else(|| job.clone(), |j| j.name.clone());
                render_log(view, job.clone(), name, log.as_ref(), UiTheme::read(cx))
            });
        match log_panel {
            Some(panel) => {
                let resized = view.clone();
                Resizable::new("runs.log-split", "Resize run and log", px(this.log_split))
                    .vertical()
                    .first(page.size_full())
                    .second(panel)
                    .first_limits(PaneLimits::new(px(120.), px(2000.)))
                    .second_limits(PaneLimits::new(px(200.), px(4000.)))
                    .on_resize(move |height: &gpui_kit::Pixels, _, cx| {
                        resized.update(cx, |this, cx| {
                            this.log_split = f32::from(*height);
                            cx.notify();
                        });
                    })
                    .into_any_element()
            }
            None => page.h_full().into_any_element(),
        }
    }

    /// The first row of the detail pane on screen, counted from 0, and
    /// how many rows it was last drawn with: the top, then a row for each
    /// job, annotation and artifact.
    #[must_use]
    pub fn detail_scroll(&self) -> (usize, usize) {
        (self.detail_list.top(), self.detail_list.len())
    }

    /// The rows of the selected run's detail pane, top to bottom. Each
    /// says which thing it is, so the pane stays where it is as a read
    /// brings rows above it, and what its height follows from, so one
    /// that changed off screen is measured again.
    fn detail_rows(&self, cx: &App) -> Vec<Row<DetailRow>> {
        let Some(run) = self.selected() else {
            return Vec::new();
        };
        // The top's height follows from most of what's read, so it's
        // measured again whenever it's near the screen; it's kept built
        // while the approval's comment has the keyboard.
        let mut rows = vec![
            Row::new(DetailRow::Top, "top").restless().focusable(
                self.approval_comment
                    .as_ref()
                    .map(|input| input.focus_handle(cx)),
            ),
        ];
        if let Some(jobs) = self.jobs() {
            // Each job's annotations, by where they are among them all.
            let annotations = self.annotations();
            let mut notes: HashMap<&str, Vec<usize>> = HashMap::new();
            for (at, annotation) in annotations.iter().enumerate() {
                notes.entry(annotation.job.as_str()).or_default().push(at);
            }
            for (index, job) in jobs.iter().enumerate() {
                rows.push(job_row(index, job));
                let of_job = job.job.as_deref().and_then(|id| notes.get(id));
                for &at in of_job.into_iter().flatten() {
                    let annotation = &annotations[at];
                    rows.push(
                        Row::new(DetailRow::Annotation(at), ("annotation", at)).stamped((
                            annotation.path.len(),
                            annotation.title.as_ref().map(String::len),
                            annotation.message.len(),
                        )),
                    );
                }
            }
        }
        // Shown once the host has been asked, so not for hosts with no
        // artifacts API.
        if self.artifacts.is_some() || self.artifacts_task.is_some() {
            rows.push(Row::new(DetailRow::ArtifactsHead, "artifacts").restless());
            if let Some((_, Ok(artifacts))) =
                self.artifacts.as_ref().filter(|(id, _)| *id == run.id)
            {
                for (index, artifact) in artifacts.iter().enumerate() {
                    rows.push(
                        Row::new(DetailRow::Artifact(index), ("artifact", &artifact.id))
                            .stamped((artifact.name.len(), artifact.expired)),
                    );
                }
            }
        }
        rows
    }

    /// One row of run `id`'s detail pane.
    fn render_detail_row(
        view: &Entity<Self>,
        id: u64,
        row: DetailRow,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        // What's selected can't change between a render and its layout,
        // but a row for another run would be wrong, so nothing is drawn.
        let run = this.selected().filter(|run| run.id == id)?;
        let theme = UiTheme::read(cx);
        Some(match row {
            DetailRow::Top => this.render_top(view, run, theme, cx),
            DetailRow::Job(index) => {
                this.render_job(view, index, this.jobs()?.get(index)?, theme, cx)
            }
            DetailRow::Annotation(at) => {
                render_annotation(view, at, this.annotations().get(at)?, theme)
            }
            DetailRow::ArtifactsHead => {
                let note = |text: SharedString, color| {
                    div()
                        .text_sm()
                        .text_color(color)
                        .child(text)
                        .into_any_element()
                };
                let c = &theme.colors;
                let note = match this.artifacts.as_ref().filter(|(run, _)| *run == id) {
                    None => Some(note("Reading artifacts…".into(), c.muted_foreground)),
                    Some((_, Err(error))) => Some(note(error.clone(), c.destructive)),
                    Some((_, Ok(artifacts))) if artifacts.is_empty() => Some(note(
                        "This run kept no artifacts.".into(),
                        c.muted_foreground,
                    )),
                    Some((_, Ok(_))) => None,
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Artifacts"),
                    )
                    .children(note)
                    .into_any_element()
            }
            DetailRow::Artifact(index) => render_artifact(
                view,
                index,
                this.artifacts()?.get(index)?,
                this.downloading.as_deref(),
                theme,
            ),
        })
    }

    /// The top of run `run`'s detail pane: its title, facts, approvals
    /// and actions, down to the heading over its jobs.
    fn render_top(
        &self,
        entity: &Entity<Self>,
        run: &CiRun,
        theme: &UiTheme,
        cx: &App,
    ) -> AnyElement {
        let this = self;
        let c = &theme.colors;
        let approvals = this.pending_approvals();
        let waiting = run.awaiting_approval || !approvals.is_empty();
        let color = if waiting {
            c.info.into()
        } else {
            check_color(run.state, cx)
        };
        let gitlab = this.kind == Some(ProviderKind::GitLab);
        // Bitbucket starts a whole new pipeline on the same commit.
        let bitbucket = this.kind == Some(ProviderKind::Bitbucket);
        let finished = run.state != CheckState::Pending;
        let failed = matches!(run.state, CheckState::Failure | CheckState::Skipped);
        let meta = |label: &'static str, value: String| {
            div()
                .flex()
                .gap(px(8.))
                .text_sm()
                .child(
                    div()
                        .w(px(96.))
                        .flex_shrink_0()
                        .text_color(c.muted_foreground)
                        .child(label),
                )
                .child(div().min_w_0().child(value))
        };
        let short: String = run.sha.chars().take(7).collect();
        let url = run.url.clone();
        let mut actions = div().flex().flex_wrap().items_center().gap(px(8.));
        if failed && !gitlab && !bitbucket {
            let entity = entity.clone();
            actions = actions.child(
                Button::new("runs.rerun-failed")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Re-run Failed Jobs")
                    .disabled(this.acting)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.rerun(true, cx));
                    }),
            );
        }
        if finished && (!gitlab || failed) {
            let entity = entity.clone();
            actions = actions.child(
                Button::new("runs.rerun")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label(if gitlab {
                        "Retry"
                    } else if bitbucket {
                        "Run Again"
                    } else {
                        "Re-run All Jobs"
                    })
                    .disabled(this.acting)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.rerun(false, cx));
                    }),
            );
        }
        if !finished {
            let entity = entity.clone();
            actions = actions.child(
                Button::new("runs.cancel")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Cancel Run")
                    .disabled(this.acting)
                    .on_click(move |_, _, cx| entity.update(cx, Self::cancel)),
            );
        }
        actions = actions.child(
            Button::new("runs.browser")
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .child(
                    lucide(LucideIcon::ExternalLink)
                        .size(px(14.))
                        .text_color(c.foreground),
                )
                .label("Open in Browser")
                .on_click(move |_, _, cx| cx.open_url(&url)),
        );
        // What stands in for the jobs until they're read, or if there
        // are none.
        let jobs: Option<AnyElement> = match &this.jobs {
            Some((id, Ok(jobs))) if *id == run.id && jobs.is_empty() => Some(
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No jobs yet.")
                    .into_any_element(),
            ),
            Some((id, Ok(_))) if *id == run.id => None,
            Some((id, Err(error))) if *id == run.id => Some(
                div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element(),
            ),
            _ => Some(
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Reading jobs…")
                    .into_any_element(),
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        lucide(if waiting {
                            LucideIcon::ShieldAlert
                        } else {
                            check_icon(run.state)
                        })
                        .size(px(20.))
                        .text_color(color),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_lg()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(run.title.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(meta("Status", run_label(run, approvals)))
                    .child(meta(
                        if gitlab { "Pipeline" } else { "Workflow" },
                        run.name.clone(),
                    ))
                    .child(meta("Branch", run.branch.clone()))
                    .child(meta("Commit", short))
                    .child(meta("Trigger", trigger(&run.event)))
                    .when_some(run.actor.clone(), |this, actor| {
                        this.child(meta("Started by", actor))
                    })
                    .child(meta("Started", when(&run.created_at))),
            )
            .when(!approvals.is_empty(), |page| {
                page.child(render_approvals(
                    entity,
                    approvals,
                    this.approval_comment.as_ref(),
                    this.reviewing,
                    this.acting,
                    theme,
                ))
            })
            .child(actions)
            .when_some(this.notice.clone(), |this, (ok, text)| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(if ok {
                            c.muted_foreground
                        } else {
                            c.destructive
                        })
                        .child(text),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Jobs"),
                    )
                    .children(jobs),
            )
            .into_any_element()
    }

    /// The row of the job at `index` of the selected run's jobs.
    fn render_job(
        &self,
        entity: &Entity<Self>,
        index: usize,
        job: &Check,
        theme: &UiTheme,
        cx: &App,
    ) -> AnyElement {
        let this = self;
        let c = &theme.colors;
        // The job whose log is open.
        let open = this
            .log
            .as_ref()
            .filter(|(run, ..)| Some(*run) == this.selected)
            .map(|(_, job, _)| job);
        let job_url = job.url.clone();
        let is_open = open.is_some() && open == job.job.as_ref();
        let row = div()
            .id(("runs.job", index))
            .group("runs-job")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(6.))
            .when(is_open, |this| this.bg(c.muted))
            .child(
                lucide(check_icon(job.state))
                    .size(px(15.))
                    .text_color(check_color(job.state, cx)),
            )
            .child(div().flex_1().min_w_0().text_sm().child(job.name.clone()))
            .child(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(state_label(job.state)),
            )
            .when_some(
                job.job
                    .clone()
                    .filter(|_| this.play != Play::Unsupported && job.state == CheckState::Manual),
                |row, id| {
                    let entity = entity.clone();
                    let starting = this.playing() == Some(id.as_str());
                    row.child(
                        Button::new(("runs.job.play", index))
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Play)
                                    .size(px(12.))
                                    .text_color(c.foreground),
                            )
                            .label(if starting { "Starting…" } else { "Run" })
                            .disabled(this.acting)
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let id = id.clone();
                                entity.update(cx, |this, cx| this.play(id, cx));
                            }),
                    )
                },
            )
            .when_some(job_url, |this, url| {
                this.child(
                    div()
                        .id(("runs.job.web", index))
                        .flex_none()
                        .p(px(2.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(c.accent))
                        .tooltip(|_, cx| {
                            crate::ui::tooltip::text_tooltip("Open job in browser".into(), cx)
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url);
                        })
                        .child(
                            lucide(LucideIcon::ExternalLink)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        ),
                )
            });
        let row = match job.job.clone() {
            Some(id) => {
                let entity = entity.clone();
                row.cursor_pointer()
                    .hover(|s| s.bg(c.muted))
                    .child(
                        div()
                            .id(("runs.job.log", index))
                            .flex_none()
                            .tooltip(move |_, cx| {
                                crate::ui::tooltip::text_tooltip(
                                    if is_open { "Hide log" } else { "Show log" }.into(),
                                    cx,
                                )
                            })
                            .child(
                                lucide(if is_open {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(px(14.))
                                .text_color(c.muted_foreground),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        let id = id.clone();
                        entity.update(cx, |this, cx| this.toggle_log(id, cx));
                    })
            }
            None => row,
        };
        row.into_any_element()
    }
}

/// The deployments a run waits on someone to approve, who may, and Approve
/// and Reject with a comment for an account that may decide.
fn render_approvals(
    entity: &Entity<RunsView>,
    approvals: &[PendingApproval],
    comment: Option<&Entity<InputState>>,
    reviewing: Option<bool>,
    acting: bool,
    theme: &UiTheme,
) -> AnyElement {
    let c = &theme.colors;
    let mut environments: Vec<&str> = approvals
        .iter()
        .map(|a| a.environment.as_str())
        .filter(|e| !e.is_empty())
        .collect();
    environments.dedup();
    let title = if environments.is_empty() {
        "Waiting for approval".to_owned()
    } else {
        format!("Waiting for approval: {}", environments.join(", "))
    };
    let mut reviewers: Vec<&str> = approvals
        .iter()
        .flat_map(|a| a.reviewers.iter().map(String::as_str))
        .collect();
    reviewers.sort_unstable();
    reviewers.dedup();
    let can_decide = approvals.iter().any(|a| a.can_approve != Some(false));
    let unknown = approvals.iter().all(|a| a.can_approve.is_none());
    // Approve and Reject decide only those this account may: say which,
    // when that isn't all of them.
    let mut mine: Vec<&str> = approvals
        .iter()
        .filter(|a| a.can_approve != Some(false))
        .map(|a| a.environment.as_str())
        .filter(|e| !e.is_empty())
        .collect();
    mine.dedup();
    let partly = can_decide && approvals.iter().any(|a| a.can_approve == Some(false));
    let note: Option<SharedString> = if !can_decide {
        Some("You aren't one of the reviewers for this deployment.".into())
    } else if partly && !mine.is_empty() {
        Some(format!("You decide only: {}.", mine.join(", ")).into())
    } else if unknown {
        Some("The host checks whether you may approve when you decide.".into())
    } else {
        None
    };
    let mut block = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(c.info.opacity(0.4))
        .bg(c.info.opacity(0.08))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    lucide(LucideIcon::ShieldAlert)
                        .size(px(15.))
                        .text_color(c.info),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title),
                ),
        )
        .when(!reviewers.is_empty(), |block| {
            block.child(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!("Reviewers: {}", reviewers.join(", "))),
            )
        })
        .when_some(note, |block, note| {
            block.child(div().text_xs().text_color(c.muted_foreground).child(note))
        });
    if can_decide {
        let busy = acting || reviewing.is_some();
        let comment = comment.cloned();
        let read = comment.clone();
        let approve = entity.clone();
        let reject = entity.clone();
        let reject_comment = read.clone();
        block = block
            .when_some(comment, |block, comment| {
                block.child(
                    div()
                        // ⌘Enter here neither decides, which wants a
                        // button pressed, nor reaches the app's Commit.
                        .on_action(|_: &crate::commands::Commit, _, _| {})
                        .child(
                            Input::new(&comment)
                                .aria_label("Comment for the deployment's reviewers"),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("runs.approve")
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Check)
                                    .size(px(14.))
                                    .text_color(c.primary_foreground),
                            )
                            .label(if reviewing == Some(true) {
                                "Approving…"
                            } else {
                                "Approve and Deploy"
                            })
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                let text = read
                                    .as_ref()
                                    .map_or_default(|c| c.read(cx).value().to_string());
                                approve.update(cx, |this, cx| {
                                    this.review_deployments(true, text, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("runs.reject")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label(if reviewing == Some(false) {
                                "Rejecting…"
                            } else {
                                "Reject"
                            })
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                let text = reject_comment
                                    .as_ref()
                                    .map_or_default(|c| c.read(cx).value().to_string());
                                reject.update(cx, |this, cx| {
                                    this.review_deployments(false, text, cx);
                                });
                            }),
                    ),
            );
    }
    block.into_any_element()
}

/// The open job's log: its name and a close button over the log, or a
/// note while it's read or if it can't be.
fn render_log(
    entity: &Entity<RunsView>,
    job: String,
    name: String,
    log: Option<&LogResult>,
    theme: &UiTheme,
) -> gpui_kit::Div {
    let c = &theme.colors;
    let entity = entity.clone();
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(6.))
        .border_b_1()
        .border_color(c.border)
        .child(
            lucide(LucideIcon::ScrollText)
                .size(px(14.))
                .text_color(c.muted_foreground),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(format!("{name} log")),
        )
        .child(
            Button::new("runs.log.close")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconSm)
                .aria_label("Close Log")
                .child(lucide(LucideIcon::X).size(px(14.)).text_color(c.foreground))
                .on_click(move |_, _, cx| {
                    let job = job.clone();
                    entity.update(cx, |this, cx| this.toggle_log(job, cx));
                }),
        );
    let body = match log {
        None => div()
            .p(px(12.))
            .text_xs()
            .text_color(c.muted_foreground)
            .child("Reading the log…")
            .into_any_element(),
        Some(Err(error)) => div()
            .p(px(12.))
            .text_xs()
            .text_color(c.destructive)
            .child(error.clone())
            .into_any_element(),
        Some(Ok(viewer)) => viewer.clone().into_any_element(),
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(c.border)
        .child(header)
        .child(div().flex_1().min_h_0().child(body))
}

/// `~/Downloads`, where the save panel starts.
pub(crate) fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

/// One of a failed job's annotations: a level icon, `path:line` and the
/// message, set in under its job. Clicking it opens its file at the line.
fn render_annotation(
    entity: &Entity<RunsView>,
    index: usize,
    annotation: &CiAnnotation,
    theme: &UiTheme,
) -> AnyElement {
    let c = &theme.colors;
    let (icon, color) = match annotation.level {
        AnnotationLevel::Failure => (LucideIcon::CircleX, c.destructive),
        AnnotationLevel::Warning => (LucideIcon::TriangleAlert, c.warning),
        AnnotationLevel::Notice => (LucideIcon::Info, c.muted_foreground),
    };
    let place = if annotation.start_line > 0 {
        format!("{}:{}", annotation.path, annotation.start_line)
    } else {
        annotation.path.clone()
    };
    let message = match &annotation.title {
        Some(title) if !annotation.message.starts_with(title.as_str()) => {
            format!("{title}: {}", annotation.message)
        }
        _ => annotation.message.clone(),
    };
    let entity = entity.clone();
    let path = annotation.path.clone();
    let line = annotation.start_line;
    div()
        .ml(px(31.))
        .mr(px(8.))
        .child(
            div()
                .id(("runs.annotation", index))
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(c.muted))
                .tooltip(|_, cx| {
                    crate::ui::tooltip::text_tooltip("Show in Files at This Line".into(), cx)
                })
                .on_click(move |_, _, cx| {
                    entity.update(cx, |this, cx| this.open_annotation(&path, line, cx));
                })
                .child(
                    div()
                        .pt(px(2.))
                        .flex_none()
                        .child(lucide(icon).size(px(13.)).text_color(color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.fonts.mono.clone())
                                .text_color(c.muted_foreground)
                                .child(place),
                        )
                        .child(div().text_sm().child(message)),
                ),
        )
        .into_any_element()
}

/// One of a run's artifacts: name, size, and Download, or Expired once
/// the host deleted it.
fn render_artifact(
    entity: &Entity<RunsView>,
    index: usize,
    artifact: &CiArtifact,
    downloading: Option<&str>,
    theme: &UiTheme,
) -> AnyElement {
    let c = &theme.colors;
    let mut details = Vec::new();
    if let Some(size) = artifact.size {
        details.push(file_size(size));
    }
    if artifact.expired {
        details.push("Expired".to_owned());
    } else if let Some(date) = artifact.expires_at.as_deref() {
        details.push(format!("Kept until {}", date.get(..10).unwrap_or(date)));
    }
    let busy = downloading == Some(artifact.id.as_str());
    let row = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(5.))
        .rounded(px(6.))
        .child(
            lucide(LucideIcon::Package)
                .size(px(15.))
                .text_color(c.muted_foreground),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_sm()
                        .when(artifact.expired, |this| this.text_color(c.muted_foreground))
                        .child(artifact.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(details.join(" · ")),
                ),
        );
    let row = if artifact.expired {
        row
    } else {
        let entity = entity.clone();
        let artifact = artifact.clone();
        row.child(
            Button::new(("runs.artifact.download", index))
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .child(
                    lucide(LucideIcon::Download)
                        .size(px(14.))
                        .text_color(c.foreground),
                )
                .label(if busy { "Downloading…" } else { "Download" })
                .disabled(downloading.is_some())
                .on_click(move |_, _, cx| {
                    let artifact = artifact.clone();
                    entity.update(cx, |this, cx| this.download(artifact, cx));
                }),
        )
    };
    row.into_any_element()
}

/// What started a run, in words: GitHub's and Gitea's event names, and
/// the like from other hosts, with anything else as the host wrote it.
fn trigger(event: &str) -> String {
    match event {
        "push" => "Push".to_owned(),
        "pull_request" | "pull_request_target" | "merge_request_event" => "Pull request".to_owned(),
        "schedule" => "Schedule".to_owned(),
        "workflow_dispatch" | "web" | "manual" => "Run by hand".to_owned(),
        other => {
            let words = other.replace('_', " ");
            let mut chars = words.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// A workflow file as `branch` has it, else as the work tree has it.
fn workflow_file(repository: &Repository, branch: Option<&str>, path: &str) -> Option<String> {
    branch
        // The branch by its full name, so a tag of the same name isn't read.
        .and_then(|branch| {
            repository
                .file_at(&format!("refs/heads/{branch}"), path)
                .ok()
                .flatten()
        })
        .or_else(|| {
            repository
                .work_dir()
                .and_then(|root| std::fs::read_to_string(root.join(path)).ok())
        })
}

fn when(text: &str) -> String {
    parse_time(text).map_or_else(|| text.get(..10).unwrap_or(text).to_owned(), ago)
}

/// A run's status in words: for one waiting on an approval, which
/// environments it waits for, once they're read.
fn run_label(run: &CiRun, approvals: &[PendingApproval]) -> String {
    let mut environments: Vec<&str> = approvals
        .iter()
        .map(|a| a.environment.as_str())
        .filter(|e| !e.is_empty())
        .collect();
    environments.dedup();
    if !approvals.is_empty() && !environments.is_empty() {
        format!("Waiting for approval: {}", environments.join(", "))
    } else if !approvals.is_empty() || run.awaiting_approval {
        "Waiting for approval".to_owned()
    } else {
        state_label(run.state).to_owned()
    }
}

fn state_label(state: CheckState) -> &'static str {
    match state {
        CheckState::Pending => "In progress",
        CheckState::Success => "Passed",
        CheckState::Failure => "Failed",
        CheckState::Skipped => "Cancelled or skipped",
        CheckState::Manual => "Waiting to be run by hand",
    }
}

impl Render for RunsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.approval_comment.is_none() {
            self.approval_comment =
                Some(cx.new(|cx| InputState::new(window, cx).placeholder("Comment (optional)")));
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let going = self
            .runs
            .iter()
            .filter(|run| run.state == CheckState::Pending && !run.awaiting_approval)
            .count();
        let body = match &self.status {
            Status::Loading if self.runs.is_empty() => Self::placeholder(
                LucideIcon::Workflow,
                "Reading CI runs…",
                "The latest 30 runs show here.",
                cx,
            ),
            Status::Unavailable(why) => {
                Self::placeholder(LucideIcon::Workflow, "No CI runs here", why, cx)
            }
            Status::Failed(why) => Self::placeholder(
                LucideIcon::TriangleExclamationPoint,
                "Bonsai could not read CI runs",
                why,
                cx,
            ),
            _ if self.runs.is_empty() => Self::placeholder(
                LucideIcon::Workflow,
                "No runs yet",
                if self.only_branch {
                    "Nothing has run on this branch. Turn off “Only this branch” to see every branch."
                } else {
                    "Runs show here once a workflow or pipeline starts."
                },
                cx,
            ),
            _ => {
                let mut list = self.list_keys.scrolls(
                    div()
                        .id("runs.list")
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .py(px(4.)),
                );
                for run in &self.runs {
                    let id = run.id;
                    let is_selected = self.selected == Some(id);
                    let waiting = run.awaiting_approval
                        || (is_selected && !self.pending_approvals().is_empty());
                    let color = if waiting {
                        c.info.into()
                    } else {
                        check_color(run.state, cx)
                    };
                    let mut details = vec![run.name.clone()];
                    if !run.branch.is_empty() {
                        details.push(run.branch.clone());
                    }
                    if !run.event.is_empty() {
                        details.push(trigger(&run.event).to_lowercase());
                    }
                    if waiting {
                        details.insert(0, "Waiting for approval".to_owned());
                    }
                    list = list.child(
                        div()
                            .id(("runs.row", id))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .mx(px(6.))
                            .my(px(1.))
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(is_selected, |this| this.bg(c.accent))
                            .hover(|s| s.bg(c.muted))
                            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(26.))
                                    .rounded(px(999.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(color.opacity(0.14))
                                    .child(
                                        lucide(if waiting {
                                            LucideIcon::ShieldAlert
                                        } else {
                                            check_icon(run.state)
                                        })
                                        .size(px(14.))
                                        .text_color(color),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_sm()
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .child(run.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_xs()
                                            .text_color(c.muted_foreground)
                                            .child(details.join(" · ")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(1.))
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(when(&run.created_at))
                                    .when_some(run.actor.clone(), gpui_kit::ParentElement::child),
                            ),
                    );
                }
                list.into_any_element()
            }
        };
        let toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(44.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("CI runs"),
                    )
                    .when(going > 0, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!("· {going} running")),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .when_some(
                        self.workflows_menu
                            .clone()
                            .filter(|_| !self.workflows().is_empty()),
                        |row, menu| {
                            let style = theme.clone();
                            let acting = self.acting;
                            row.child(
                                Menu::new(&menu, "Run workflow")
                                    .trigger_style_with(move |button| {
                                        style_button(
                                            button,
                                            acting,
                                            ButtonVariant::Outline,
                                            ButtonSize::Xs,
                                            &style,
                                        )
                                    })
                                    .trigger(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(
                                                lucide(LucideIcon::Play)
                                                    .size(px(12.))
                                                    .text_color(c.foreground),
                                            )
                                            .child("Run Workflow…"),
                                    ),
                            )
                            .child(div().w(px(4.)))
                        },
                    )
                    .child("Only this branch")
                    .child(
                        Switch::new("runs.only-branch")
                            .checked(self.only_branch)
                            .aria_label("Show only the current branch's runs")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.set_only_branch(*checked, cx);
                            })),
                    ),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            // The runs below are as they were last read.
            .when_some(
                self.stale()
                    .map(SharedString::new)
                    .filter(|_| self.status == Status::Ready && !self.runs.is_empty()),
                |this, why| this.child(crate::hosted::not_updated("runs.stale", &why, cx)),
            )
            .child(
                // The list's pane takes the keyboard: see `list_keys`.
                self.list_keys
                    .pane(div().flex_1().min_h_0(), cx, Self::move_selection)
                    .child(body),
            )
            .child(self.render_inputs(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{Check, CheckState, CiRun, PendingApproval};

    use super::{DetailStale, JobPick, job_row, run_label, trigger};

    /// Before, a check whose job wasn't among the run's opened the log
    /// of the first job that failed, under the check's name.
    #[test]
    fn a_check_opens_its_own_jobs_log_or_none() {
        let job = |id: &str, name: &str, state: CheckState, url: &str| Check {
            run: None,
            name: name.into(),
            state,
            url: Some(url.into()),
            job: Some(id.into()),
        };
        let jobs = [
            job(
                "21",
                "core",
                CheckState::Success,
                "https://h/r/runs/42/job/21",
            ),
            job(
                "22",
                "lint",
                CheckState::Failure,
                "https://h/r/runs/42/job/22",
            ),
        ];
        let pick = |id: Option<&str>, name: &str, url: Option<&str>| JobPick {
            id: id.map(str::to_owned),
            name: name.into(),
            url: url.map(str::to_owned),
        };
        // By its id, then its page, then its name.
        assert_eq!(pick(Some("21"), "x", None).of(&jobs).as_deref(), Some("21"));
        assert_eq!(
            pick(None, "x", Some("https://h/r/runs/42/job/21?pr=1"))
                .of(&jobs)
                .as_deref(),
            Some("21")
        );
        assert_eq!(
            pick(None, "CI / core (push)", None).of(&jobs).as_deref(),
            Some("21")
        );
        // A job that isn't there: no log, not the failed job's.
        assert_eq!(pick(Some("99"), "docs", None).of(&jobs), None);
        assert_eq!(pick(None, "docs", None).of(&jobs), None);
        assert_eq!(
            pick(None, "", Some("https://h/r/runs/42/job/99")).of(&jobs),
            None
        );
        // Nothing named: the first that failed, as a run opens.
        assert_eq!(JobPick::default().of(&jobs).as_deref(), Some("22"));
    }

    #[test]
    fn a_job_row_is_the_job_wherever_it_is() {
        let job = |id: Option<&str>, name: &str| Check {
            run: None,
            name: name.into(),
            state: CheckState::Success,
            url: None,
            job: id.map(Into::into),
        };
        let macos = job(Some("22"), "macos");
        // A job listed above it doesn't make it another row.
        assert_eq!(job_row(1, &macos).id(), job_row(0, &macos).id());
        assert_ne!(
            job_row(0, &macos).id(),
            job_row(0, &job(Some("21"), "macos")).id()
        );
        // A job with no id is the one at its place.
        let status = job(None, "lint");
        assert_ne!(job_row(0, &status).id(), job_row(1, &status).id());
        // A new name of the same length is measured again.
        assert_ne!(
            job_row(0, &macos).stamp(),
            job_row(0, &job(Some("22"), "linux")).stamp()
        );
    }

    #[test]
    fn says_which_environments_a_run_waits_for() {
        let mut run = CiRun {
            id: 1,
            name: "Deploy".into(),
            title: "Ship".into(),
            branch: "main".into(),
            sha: "abc".into(),
            event: "push".into(),
            state: CheckState::Pending,
            created_at: String::new(),
            url: String::new(),
            actor: None,
            awaiting_approval: false,
        };
        assert_eq!(run_label(&run, &[]), "In progress");
        run.awaiting_approval = true;
        assert_eq!(run_label(&run, &[]), "Waiting for approval");
        let approval = |environment: &str| PendingApproval {
            id: "1".into(),
            environment: environment.into(),
            can_approve: Some(true),
            reviewers: Vec::new(),
        };
        assert_eq!(
            run_label(&run, &[approval("production"), approval("staging")]),
            "Waiting for approval: production, staging"
        );
        // GitLab's manual jobs wait too, once a deployment is found.
        run.awaiting_approval = false;
        run.state = CheckState::Manual;
        assert_eq!(
            run_label(&run, &[approval("production")]),
            "Waiting for approval: production"
        );
    }

    #[test]
    fn names_what_started_a_run() {
        assert_eq!(trigger("push"), "Push");
        assert_eq!(trigger("pull_request"), "Pull request");
        assert_eq!(trigger("schedule"), "Schedule");
        assert_eq!(trigger("workflow_dispatch"), "Run by hand");
        assert_eq!(trigger("merge_group"), "Merge group");
        assert_eq!(trigger(""), "");
    }

    #[test]
    fn a_runs_parts_that_stay_as_last_read_say_why() {
        let failed: Result<(), bonsai_providers::Error> = Err(bonsai_providers::Error::NotFound);
        // A failure in place of what was never read says so there.
        let mut stale = DetailStale {
            artifacts: DetailStale::after(10, &failed, false),
            ..DetailStale::default()
        };
        assert_eq!(stale.why(10), None);
        // Artifacts and approvals shown that couldn't be read again.
        stale.artifacts = DetailStale::after(10, &failed, true);
        stale.approvals = DetailStale::after(10, &failed, true);
        let why = stale.why(10).map(str::to_owned);
        assert!(why.is_some());
        // Not another run's.
        assert_eq!(stale.why(11), None);
        // Each part's read that works takes its own away.
        stale.artifacts = DetailStale::after(10, &Ok(()), true);
        assert_eq!(stale.why(10).map(str::to_owned), why);
        stale.approvals = DetailStale::after(10, &Ok(()), true);
        assert_eq!(stale.why(10), None);
    }
}
