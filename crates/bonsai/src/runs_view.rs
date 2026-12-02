//! The CI Runs view: the repository's latest GitHub Actions workflow runs,
//! GitLab pipelines or Bitbucket Pipelines, with each run's jobs, and buttons to run one again or
//! stop it. Read again every 20 seconds while a run is going.

use std::time::Duration;

use bonsai_git::Head;
use bonsai_providers::{Check, CheckState, CiRun, ProviderKind};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Task, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    activity_panel::ago,
    hosted::{HostedEnv, check_color, check_icon, parse_time, read_session},
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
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
                    "Bonsai reads CI runs from GitHub Actions, GitLab pipelines and Bitbucket Pipelines, not {} yet.",
                    provider.kind().name()
                )
                .into(),
            );
            cx.notify();
            return;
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
                cx.notify();
            });
        }));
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
                    let mut list = div().flex().flex_col().gap(px(2.));
                    for (index, job) in jobs.iter().enumerate() {
                        let job_url = job.url.clone();
                        list = list.child(
                            div()
                                .id(("runs.job", index))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .when_some(job_url, |this, url| {
                                    this.cursor_pointer()
                                        .hover(|s| s.bg(c.muted))
                                        .on_click(move |_, _, cx| cx.open_url(&url))
                                })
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
                                ),
                        );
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
                                .child(meta("Trigger", run.event.replace('_', " ")))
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
                        ),
                )
                .into_any_element()
        })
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
                LucideIcon::TriangleAlert,
                "Bonsai could not read CI runs",
                why,
                cx,
            ),
            _ if self.runs.is_empty() => Self::placeholder(
                LucideIcon::Workflow,
                "No runs yet",
                if self.only_branch {
                    "Nothing has run on this branch. Turn off Only This Branch to see every branch."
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
                        details.push(run.event.replace('_', " "));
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
                            .child("CI Runs"),
                    )
                    .when(going > 0, |this| {
                        this.child(div().text_xs().text_color(c.muted_foreground).child(
                            if going == 1 {
                                "1 running".to_owned()
                            } else {
                                format!("{going} running")
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child("Only This Branch")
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
