//! The CI Runs view: the repository's latest GitHub Actions workflow runs,
//! GitLab pipelines, Bitbucket Pipelines or Gitea and Forgejo Actions runs,
//! with each run's jobs, buttons to run one again or stop it, and a Run menu
//! that starts a workflow or pipeline on the current branch. A run's
//! artifacts can be downloaded, and a failed GitHub job's annotations open
//! their file at the line. Read again every 20 seconds while a run is going.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use bonsai_git::Head;
use bonsai_providers::{
    AnnotationLevel, Check, CheckState, CiAnnotation, CiArtifact, CiRun, ProviderKind, Workflow,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    activity_panel::ago,
    hosted::{HostedEnv, check_color, check_icon, parse_time, read_session},
    releases_view::file_size,
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        menu::{Menu, MenuItem, MenuState},
        switch::Switch,
        theme::UiTheme,
    },
};

/// How often runs are read again while one is queued or running.
const POLL: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    /// Why runs can't be shown here, and what to do about it.
    Unavailable(SharedString),
    Failed(SharedString),
}

/// What the CI Runs view asks the workspace to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunsEvent {
    /// Show a work tree file in Files at a line, for an annotation.
    OpenFile(PathBuf, usize),
}

pub struct RunsView {
    model: Entity<RepositoryModel>,
    env: HostedEnv,
    kind: Option<ProviderKind>,
    runs: Vec<CiRun>,
    status: Status,
    selected: Option<u64>,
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
    /// The job whose log is open, by run id and job id, and its lines once
    /// read.
    log: Option<(u64, String, Option<LogResult>)>,
    log_task: Option<Task<()>>,
    /// The workflows that can be started by hand, once read, and the menu
    /// that lists them.
    workflows: Option<Vec<Workflow>>,
    workflows_menu: Option<Entity<MenuState>>,
    workflows_task: Option<Task<()>>,
    /// Reads the runs a moment after one is started, so it shows.
    started_task: Option<Task<()>>,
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
}

impl EventEmitter<RunsEvent> for RunsView {}

/// A job log once read, or why it couldn't be.
type LogResult = Result<JobLog, SharedString>;

/// How many of a log's last lines are shown.
const LOG_TAIL: usize = 300;

/// The end of a CI job's log, cleaned up to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobLog {
    pub lines: Vec<LogLine>,
    /// How many lines the whole log has.
    pub total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub text: String,
    /// Reads as an error, so it stands out.
    pub error: bool,
}

/// Cleans a CI log for reading: drops colour codes, GitHub's timestamps and
/// group markers (`##[group]`, or `::group::` from Gitea and Forgejo
/// runners) and GitLab's section markers, marks error lines, and keeps the
/// last [`LOG_TAIL`] lines.
#[must_use]
pub fn job_log(text: &str) -> JobLog {
    let mut lines = Vec::new();
    for raw in text.lines() {
        // A carriage return redraws the line: only the last part shows.
        let shown = raw.rsplit('\r').next().unwrap_or(raw);
        let mut line = strip_ansi(shown);
        if let Some(rest) = timestamped(&line).map(str::to_owned) {
            line = rest;
        }
        if line.starts_with("##[endgroup]")
            || line.starts_with("::endgroup::")
            || (line.is_empty() && raw.contains("section_"))
        {
            continue;
        }
        let (line, marked) = if let Some(rest) = line
            .strip_prefix("##[group]")
            .or_else(|| line.strip_prefix("::group::"))
        {
            (format!("▸ {rest}"), false)
        } else if let Some(rest) = line
            .strip_prefix("##[error]")
            .or_else(|| line.strip_prefix("::error::"))
        {
            (rest.to_owned(), true)
        } else if let Some(rest) = line.strip_prefix("##[warning]") {
            (rest.to_owned(), false)
        } else {
            (line, false)
        };
        let lower = line.trim_start().to_ascii_lowercase();
        let error = marked
            || lower.starts_with("error")
            || lower.starts_with("fatal:")
            || lower.contains("panicked at")
            || line.contains("FAILED");
        lines.push(LogLine { text: line, error });
    }
    let total = lines.len();
    let lines = lines.split_off(total.saturating_sub(LOG_TAIL));
    JobLog { lines, total }
}

/// `line` without terminal escape sequences, such as colours.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            // Parameters, then one final letter.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

/// The rest of a line GitHub starts with a timestamp, such as
/// `2026-12-01T09:00:01.1234567Z `.
fn timestamped(line: &str) -> Option<&str> {
    let (stamp, rest) = line.split_once(' ')?;
    let bytes = stamp.as_bytes();
    (bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[10] == b'T'
        && stamp.ends_with('Z')
        && bytes[..4].iter().all(u8::is_ascii_digit))
    .then_some(rest)
}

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
            jobs: None,
            only_branch: false,
            active: false,
            notice: None,
            acting: false,
            task: None,
            jobs_task: None,
            action_task: None,
            poll: None,
            log: None,
            log_task: None,
            workflows: None,
            workflows_menu: None,
            workflows_task: None,
            started_task: None,
            artifacts: None,
            artifacts_task: None,
            annotations: None,
            annotations_task: None,
            downloading: None,
            download_task: None,
        }
    }

    /// Shown: reads the runs.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        self.load(cx);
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
                match result {
                    Ok(runs) => {
                        this.runs = runs;
                        this.status = Status::Ready;
                        if this.selected().is_none() {
                            this.selected = this.runs.first().map(|run| run.id);
                        }
                        this.load_jobs(cx);
                        this.schedule_poll(cx);
                    }
                    Err(error) => this.status = Status::Failed(error.to_string().into()),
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
    /// is in the work tree is offered only when it allows that.
    fn load_workflows(&mut self, cx: &mut Context<Self>) {
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        let root = self
            .model
            .read(cx)
            .repository()
            .work_dir()
            .map(std::path::Path::to_path_buf);
        // GitHub, Gitea and Forgejo list every workflow, not only those
        // that can be started by hand.
        let check_files = matches!(provider.kind(), ProviderKind::GitHub | ProviderKind::Gitea);
        self.workflows_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.workflows(&api, &full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.workflows_task = None;
                let workflows: Vec<Workflow> = result
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|w| {
                        !check_files
                            || root.as_ref().is_none_or(|root| {
                                std::fs::read_to_string(root.join(&w.path))
                                    .map_or(true, |text| text.contains("workflow_dispatch"))
                            })
                    })
                    .collect();
                let weak = cx.entity().downgrade();
                let items: Vec<MenuItem> =
                    std::iter::once(MenuItem::label("runs.start.heading", "Run on This Branch"))
                        .chain(workflows.iter().enumerate().map(|(index, workflow)| {
                            let weak = weak.clone();
                            let id = workflow.id.clone();
                            let name = workflow.name.clone();
                            MenuItem::new(("runs.start", index), workflow.name.clone())
                                .description(workflow.path.clone())
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |this, cx| this.start(&id, &name, cx));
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

    /// Starts a workflow on the current branch.
    pub fn start(&mut self, workflow: &str, name: &str, cx: &mut Context<Self>) {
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
                .start_run(&api, &full_name, &workflow, &branch)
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
                        this.load(cx);
                        // Hosts queue a run a moment after they accept it.
                        this.started_task = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(4)).await;
                            let _ = this.update(cx, |this, cx| {
                                this.started_task = None;
                                this.load(cx);
                            });
                        }));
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

    /// Reads the runs again in 20 seconds while one is going and the view
    /// is shown.
    fn schedule_poll(&mut self, cx: &mut Context<Self>) {
        let going = self.runs.iter().any(|run| run.state == CheckState::Pending);
        if !going || !self.active {
            self.poll = None;
            return;
        }
        self.poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POLL).await;
            let _ = this.update(cx, |this, cx| {
                this.poll = None;
                if this.active {
                    this.load(cx);
                }
            });
        }));
    }

    pub fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.selected == Some(id) {
            return;
        }
        self.selected = Some(id);
        self.notice = None;
        self.load_jobs(cx);
        cx.notify();
    }

    fn load_jobs(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            self.jobs = None;
            return;
        };
        self.load_artifacts(id, cx);
        self.load_annotations(id, cx);
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        self.jobs_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_run_jobs(&api, &full_name, id).await;
            let _ = this.update(cx, |this, cx| {
                this.jobs_task = None;
                this.jobs = Some((id, result.map_err(|e| e.to_string().into())));
                // Open the first failed job's log, unless one is open.
                if this.log.as_ref().is_none_or(|(run, ..)| *run != id)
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

    /// Reads a run's artifacts, unless they're read and the run is done.
    fn load_artifacts(&mut self, id: u64, cx: &mut Context<Self>) {
        let pending = self
            .selected()
            .is_some_and(|run| run.state == CheckState::Pending);
        // A failed read is tried again.
        if !pending && matches!(&self.artifacts, Some((run, Ok(_))) if *run == id) {
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        if !provider.can_list_artifacts() {
            self.artifacts = None;
            return;
        }
        self.artifacts_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_artifacts(&api, &full_name, id).await;
            let _ = this.update(cx, |this, cx| {
                this.artifacts_task = None;
                this.artifacts = Some((id, result.map_err(|e| e.to_string().into())));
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
        self.log = Some((run, job.clone(), None));
        self.log_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.ci_job_log(&api, &full_name, run, &job).await;
            let log = cx
                .background_executor()
                .spawn(async move { result.map(|text| job_log(&text)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.log_task = None;
                if let Some((r, j, slot)) = &mut this.log
                    && *r == run
                    && *j == job
                {
                    *slot = Some(log.map_err(|e| e.to_string().into()));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The open log's job id and its lines, once read.
    #[must_use]
    pub fn open_log(&self) -> Option<(&str, Option<&JobLog>)> {
        let (run, job, log) = self.log.as_ref()?;
        (Some(*run) == self.selected)
            .then(|| (job.as_str(), log.as_ref().and_then(|log| log.as_ref().ok())))
    }

    /// Runs the selected run again: only its failed jobs, or all of them.
    pub fn rerun(&mut self, failed_only: bool, cx: &mut Context<Self>) {
        self.act(
            move |provider, api, full_name, id| {
                provider.rerun_ci_run(api, full_name, id, failed_only)
            },
            "Started again. It shows here once the host queues it.",
            cx,
        );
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
                match result {
                    Ok(()) => {
                        this.notice = Some((true, done.into()));
                        this.load(cx);
                    }
                    Err(error) => this.notice = Some((false, error.to_string().into())),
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

    /// The selected run, its jobs and what can be done with it.
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let entity = view.clone();
        view.update(cx, |this, cx| {
            let theme = UiTheme::read(cx).clone();
            let c = &theme.colors;
            let Some(run) = this.selected().cloned() else {
                return Self::placeholder(
                    LucideIcon::Workflow,
                    "No run selected",
                    "Pick a run to see its jobs.",
                    cx,
                );
            };
            let color = check_color(run.state, cx);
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
            let jobs: AnyElement = match &this.jobs {
                Some((id, Ok(jobs))) if *id == run.id && jobs.is_empty() => div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No jobs yet.")
                    .into_any_element(),
                Some((id, Ok(jobs))) if *id == run.id => {
                    let annotations = this.annotations().to_vec();
                    let mut list = div().flex().flex_col().gap(px(2.));
                    let open = this
                        .log
                        .as_ref()
                        .filter(|(r, ..)| *r == run.id)
                        .map(|(_, job, log)| (job.clone(), log.clone()));
                    for (index, job) in jobs.iter().enumerate() {
                        let job_url = job.url.clone();
                        let is_open = open
                            .as_ref()
                            .is_some_and(|(id, _)| Some(id) == job.job.as_ref());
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
                                            crate::ui::tooltip::text_tooltip(
                                                "Open job in browser".into(),
                                                cx,
                                            )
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
                                                    if is_open { "Hide log" } else { "Show log" }
                                                        .into(),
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
                        list = list.child(row);
                        let notes: Vec<&CiAnnotation> = annotations
                            .iter()
                            .filter(|a| job.job.as_ref() == Some(&a.job))
                            .collect();
                        if !notes.is_empty() {
                            list = list.child(render_annotations(&entity, index, &notes, &theme));
                        }
                        if is_open && let Some((_, log)) = &open {
                            list = list.child(render_log(log.as_ref(), &theme));
                        }
                    }
                    list.into_any_element()
                }
                Some((id, Err(error))) if *id == run.id => div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element(),
                _ => div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Reading jobs…")
                    .into_any_element(),
            };
            // Shown once the host has been asked, so not for hosts with
            // no artifacts API.
            let listed = this.artifacts.is_some() || this.artifacts_task.is_some();
            let artifacts = listed.then(|| {
                render_artifacts(
                    &entity,
                    this.artifacts
                        .as_ref()
                        .filter(|(id, _)| *id == run.id)
                        .map(|(_, artifacts)| artifacts),
                    this.downloading.as_deref(),
                    &theme,
                )
            });
            div()
                .id("runs.detail")
                .size_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .p(px(20.))
                        .max_w(px(760.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    lucide(check_icon(run.state))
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
                                .child(meta("Status", state_label(run.state).to_owned()))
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
                                .child(jobs),
                        )
                        .when_some(artifacts, |this, artifacts| {
                            this.child(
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
                                    .child(artifacts),
                            )
                        }),
                )
                .into_any_element()
        })
    }
}

/// An open job log: its last lines in a monospaced block, errors in red.
fn render_log(log: Option<&Result<JobLog, SharedString>>, theme: &UiTheme) -> gpui_kit::Div {
    let c = &theme.colors;
    let block = div()
        .mx(px(8.))
        .mb(px(6.))
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(c.border)
        .bg(c.muted.opacity(0.5))
        .text_xs();
    match log {
        None => block
            .text_color(c.muted_foreground)
            .child("Reading the log…"),
        Some(Err(error)) => block.text_color(c.destructive).child(error.clone()),
        Some(Ok(log)) if log.lines.is_empty() => block
            .text_color(c.muted_foreground)
            .child("The log is empty."),
        Some(Ok(log)) => block
            .flex()
            .flex_col()
            .when(log.total > log.lines.len(), |this| {
                this.child(
                    div()
                        .pb(px(6.))
                        .text_color(c.muted_foreground)
                        .child(format!(
                            "The last {} of {} lines. Open in Browser for the rest.",
                            log.lines.len(),
                            log.total
                        )),
                )
            })
            .child(
                // Long lines scroll sideways rather than wrap, as in a
                // terminal.
                div()
                    .id("runs.log.lines")
                    .overflow_x_scroll()
                    .font_family(theme.fonts.mono.clone())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .children(log.lines.iter().map(|line| {
                                div()
                                    .whitespace_nowrap()
                                    .when(line.error, |this| this.text_color(c.destructive))
                                    .child(if line.text.is_empty() {
                                        " ".to_owned()
                                    } else {
                                        line.text.clone()
                                    })
                            })),
                    ),
            ),
    }
}

/// `~/Downloads`, where the save panel starts.
fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

/// A failed job's annotations: each a level icon, `path:line` and the
/// message. Clicking one opens its file at the line.
fn render_annotations(
    entity: &Entity<RunsView>,
    job: usize,
    annotations: &[&CiAnnotation],
    theme: &UiTheme,
) -> gpui_kit::Div {
    let c = &theme.colors;
    let mut list = div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .ml(px(31.))
        .mr(px(8.))
        .mb(px(4.));
    for (index, annotation) in annotations.iter().enumerate() {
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
        list = list.child(
            div()
                .id(("runs.annotation", job * 1000 + index))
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
        );
    }
    list
}

/// A run's artifacts: name, size, and Download, or Expired once the host
/// deleted it.
fn render_artifacts(
    entity: &Entity<RunsView>,
    artifacts: Option<&Result<Vec<CiArtifact>, SharedString>>,
    downloading: Option<&str>,
    theme: &UiTheme,
) -> AnyElement {
    let c = &theme.colors;
    let note = |text: SharedString, color| {
        div()
            .text_sm()
            .text_color(color)
            .child(text)
            .into_any_element()
    };
    let artifacts = match artifacts {
        None => return note("Reading artifacts…".into(), c.muted_foreground),
        Some(Err(error)) => return note(error.clone(), c.destructive),
        Some(Ok(artifacts)) if artifacts.is_empty() => {
            return note("This run kept no artifacts.".into(), c.muted_foreground);
        }
        Some(Ok(artifacts)) => artifacts,
    };
    let mut list = div().flex().flex_col().gap(px(2.));
    for (index, artifact) in artifacts.iter().enumerate() {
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
        list = list.child(row);
    }
    list.into_any_element()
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

fn when(text: &str) -> String {
    parse_time(text).map_or_else(|| text.get(..10).unwrap_or(text).to_owned(), ago)
}

fn state_label(state: CheckState) -> &'static str {
    match state {
        CheckState::Pending => "In progress",
        CheckState::Success => "Passed",
        CheckState::Failure => "Failed",
        CheckState::Skipped => "Cancelled or skipped",
    }
}

impl Render for RunsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let going = self
            .runs
            .iter()
            .filter(|run| run.state == CheckState::Pending)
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
                let mut list = div()
                    .id("runs.list")
                    .size_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .py(px(4.));
                for run in &self.runs {
                    let id = run.id;
                    let is_selected = self.selected == Some(id);
                    let color = check_color(run.state, cx);
                    let mut details = vec![run.name.clone()];
                    if !run.branch.is_empty() {
                        details.push(run.branch.clone());
                    }
                    if !run.event.is_empty() {
                        details.push(trigger(&run.event).to_lowercase());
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
                                        lucide(check_icon(run.state))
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
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::{LOG_TAIL, job_log, trigger};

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
    fn cleans_gitlab_sections_and_keeps_the_tail() {
        let text = "\u{1b}[0Ksection_start:1700000000:step_script\r\u{1b}[0K\u{1b}[36;1m$ cargo test\u{1b}[0;m\n\
                    thread 'main' panicked at src/lib.rs:4:5\n\
                    \u{1b}[0Ksection_end:1700000001:step_script\r\u{1b}[0K\n\
                    fatal: not a git repository\n";
        let log = job_log(text);
        let lines: Vec<(&str, bool)> = log
            .lines
            .iter()
            .map(|line| (line.text.as_str(), line.error))
            .collect();
        assert_eq!(
            lines,
            [
                ("$ cargo test", false),
                ("thread 'main' panicked at src/lib.rs:4:5", true),
                ("fatal: not a git repository", true),
            ]
        );

        let many = (0..LOG_TAIL + 5).fold(String::new(), |mut text, n| {
            text.push_str("line ");
            text.push_str(&n.to_string());
            text.push('\n');
            text
        });
        let log = job_log(&many);
        assert_eq!(log.total, LOG_TAIL + 5);
        assert_eq!(log.lines.len(), LOG_TAIL);
        assert_eq!(log.lines[0].text, "line 5");
    }

    #[test]
    fn cleans_gitea_and_forgejo_runner_groups() {
        let text = "2026-12-08T21:58:01.1234567Z ::group::Run pytest -q\n\
                    2026-12-08T21:58:02.1234567Z 1 failed, 14 passed in 0.42s\n\
                    2026-12-08T21:58:03.1234567Z ::endgroup::\n\
                    2026-12-08T21:58:04.1234567Z ::error::Process completed with exit code 1.\n";
        let log = job_log(text);
        let lines: Vec<(&str, bool)> = log
            .lines
            .iter()
            .map(|line| (line.text.as_str(), line.error))
            .collect();
        assert_eq!(
            lines,
            [
                ("▸ Run pytest -q", false),
                ("1 failed, 14 passed in 0.42s", false),
                ("Process completed with exit code 1.", true),
            ]
        );
    }
}
