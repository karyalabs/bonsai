//! Fetch, pull and push for the active repository, with progress and
//! cancel (CONTEXT.md: Sync).

use bonsai_git::{Branch, Head, PullMode, PushRequest, Remote, Snapshot};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled, Subscription, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    confirm::{self, Confirm},
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        checkbox::Checkbox,
        dialog::{DialogHandle, dialog},
        input::InputEvent,
        menu::{Menu, MenuItem, MenuState},
        progress::Progress,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
    workspace::title_bar::{bar_button, ghost_trigger},
};

/// Where a push of the current branch goes, worked out from the snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushPlan {
    /// Push to the branch's upstream, or to the remote it pushes to when
    /// that is another (`pushRemote`/`pushDefault`, as for a fork).
    Upstream(PushRequest),
    /// The branch has no upstream: publish it to one of these remotes.
    Publish {
        branch: String,
        remotes: Vec<String>,
    },
    /// Nothing to push: detached, unborn or no remotes.
    Unavailable(&'static str),
}

impl PushPlan {
    #[must_use]
    pub fn from_snapshot(snapshot: &Snapshot) -> Self {
        let Head::Branch { name, oid: Some(_) } = &snapshot.head else {
            return Self::Unavailable("Switch to a branch with commits to push.");
        };
        if snapshot.remotes.is_empty() {
            return Self::Unavailable("Add a remote to push to.");
        }
        // `git push` would take it there, so Push does too. The snapshot
        // only keeps push targets that are remotes here.
        if let Some(push) = snapshot
            .branches
            .iter()
            .find(|b| b.name == *name)
            .and_then(|b| b.push.as_ref())
            .filter(|p| snapshot.remotes.iter().any(|r| r.name == p.remote))
        {
            return Self::Upstream(PushRequest::new(push.remote.clone(), push.branch.clone()));
        }
        if let Some(request) = upstream_request(snapshot, name) {
            return Self::Upstream(request);
        }
        let mut remotes: Vec<String> = snapshot.remotes.iter().map(|r| r.name.clone()).collect();
        // The remote pushes go to by default first, then `origin`, as Git.
        let first = snapshot.push_default.as_deref().unwrap_or("origin");
        remotes.sort_by_key(|r| (r != first, r != "origin", r.clone()));
        Self::Publish {
            branch: name.clone(),
            remotes,
        }
    }
}

/// A push of `branch` to its upstream, when it has one on a known remote.
#[must_use]
pub fn upstream_request(snapshot: &Snapshot, branch: &str) -> Option<PushRequest> {
    branch_upstream(&snapshot.branches, &snapshot.remotes, branch)
}

/// [`upstream_request`] from just the branches and remotes it reads.
fn branch_upstream(branches: &[Branch], remotes: &[Remote], branch: &str) -> Option<PushRequest> {
    let upstream = branches
        .iter()
        .find(|b| b.name == branch)
        .and_then(|b| b.upstream.as_ref())
        .filter(|u| !u.gone)?;
    // The longest remote name that prefixes the upstream wins, since
    // remote names may contain `/`.
    let remote = remotes
        .iter()
        .filter(|r| upstream.name.starts_with(&format!("{}/", r.name)))
        .max_by_key(|r| r.name.len())?;
    let remote_branch = &upstream.name[remote.name.len() + 1..];
    Some(PushRequest::new(remote.name.clone(), branch.to_owned()).to_branch(remote_branch))
}

/// Where `branch`'s own commits start: the main branch's upstream, else
/// the main branch, unless `branch` is the main branch.
#[must_use]
pub fn main_base(snapshot: &Snapshot, branch: &str) -> Option<String> {
    let main = ["main", "master", "trunk", "develop"]
        .into_iter()
        .find_map(|name| snapshot.branches.iter().find(|b| b.name == name))?;
    if main.name == branch {
        return None;
    }
    Some(
        main.upstream
            .as_ref()
            .filter(|u| !u.gone)
            .map_or_else(|| main.name.clone(), |u| u.name.clone()),
    )
}

/// The force pushes that bring a rebased stack's remote branches up to
/// date: every branch in `stack` with an upstream on the current branch's
/// remote, when at least one of them differs from its upstream and there
/// are two or more. Lowest first, ending with the current branch.
#[must_use]
pub fn stack_pushes(
    branches: &[Branch],
    remotes: &[Remote],
    current: &str,
    stack: &[String],
) -> Vec<PushRequest> {
    let Some(remote) = branch_upstream(branches, remotes, current).map(|r| r.remote) else {
        return Vec::new();
    };
    let requests: Vec<PushRequest> = stack
        .iter()
        .filter_map(|name| branch_upstream(branches, remotes, name))
        .filter(|r| r.remote == remote)
        .map(PushRequest::force_with_lease)
        .collect();
    let differs = requests.iter().any(|r| {
        branches
            .iter()
            .find(|b| b.name == r.branch)
            .and_then(|b| b.upstream.as_ref())
            .is_some_and(|u| u.ahead > 0 || u.behind > 0)
    });
    if requests.len() < 2 || !differs {
        return Vec::new();
    }
    requests
}

pub struct SyncBar {
    model: Entity<RepositoryModel>,
    pull_menu: Entity<MenuState>,
    push_menu: Entity<MenuState>,
    rebase: bool,
    force: DialogHandle,
    /// What the force push dialog would push: one branch, or a stack.
    force_requests: Vec<PushRequest>,
    /// The last single-branch force push, which Overwrite… repeats when its
    /// lease stopped it.
    last_force: Option<PushRequest>,
    /// Force pushes for the current branch's stack, worked out after each
    /// refresh.
    stack: Vec<PushRequest>,
    stack_task: Option<gpui_kit::Task<()>>,
    /// Why the last push did nothing.
    notice: Option<&'static str>,
    /// The pull in flight that a push follows once it lands.
    push_after: Option<SharedString>,
    /// The push with options that Pull and Push repeats after the pull,
    /// so a `ci.skip` isn't lost on the way.
    push_after_request: Option<PushRequest>,
    /// The last push with options, which a refusal can repeat without them.
    last_with_options: Option<PushRequest>,
    /// Push with Options: the push it changes, and the options picked.
    options: DialogHandle,
    options_request: Option<PushRequest>,
    options_picked: PushChoices,
    options_more: Option<Entity<TextareaState>>,
    _events: Subscription,
}

/// GitLab's push options that Push with Options offers as checkboxes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent checkboxes")]
pub struct PushChoices {
    pub skip_ci: bool,
    pub merge_request: bool,
    pub draft: bool,
    pub auto_merge: bool,
    pub delete_branch: bool,
}

/// `key="a value"` as `key=a value`: Git sends an option as it is, quotes
/// and all, while GitLab's docs write values in shell quotes.
fn unquote(option: &str) -> String {
    if let Some((key, value)) = option.split_once('=') {
        let value = value.trim();
        for quote in ['"', '\''] {
            if let Some(inner) = value
                .strip_prefix(quote)
                .and_then(|v| v.strip_suffix(quote))
                .filter(|_| value.len() >= 2)
            {
                return format!("{key}={inner}");
            }
        }
    }
    option.to_owned()
}

impl PushChoices {
    /// The push options these send, then `more`'s lines, trimmed, with
    /// blank ones left out.
    #[must_use]
    pub fn options(self, more: &str) -> Vec<String> {
        let mut options: Vec<String> = [
            (self.skip_ci, "ci.skip"),
            (self.merge_request, "merge_request.create"),
            (self.merge_request && self.draft, "merge_request.draft"),
            // The older name, which GitLab still takes (17.11 added
            // merge_request.auto_merge), so older servers understand it too.
            // Not with ci.skip: there'd be no pipeline to wait for.
            (
                self.merge_request && self.auto_merge && !self.skip_ci,
                "merge_request.merge_when_pipeline_succeeds",
            ),
            (
                self.merge_request && self.delete_branch,
                "merge_request.remove_source_branch",
            ),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, option)| option.to_owned())
        .collect();
        options.extend(
            more.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(unquote),
        );
        options
    }
}

impl SyncBar {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            match event {
                RepositoryEvent::SnapshotChanged => {
                    this.load_stack(cx);
                    this.rebuild_menus(cx);
                }
                RepositoryEvent::OperationFinished { name, error, .. }
                    if this.push_after.as_ref() == Some(name) =>
                {
                    this.push_after = None;
                    let again = this.push_after_request.take();
                    if error.is_none() {
                        match again {
                            Some(request) => this.run_push(request, cx),
                            None => {
                                this.push(cx);
                            }
                        }
                    }
                }
                RepositoryEvent::FilesEdited | RepositoryEvent::OperationFinished { .. } => {}
            }
            cx.notify();
        });
        let mut this = Self {
            model,
            pull_menu: cx.new(|cx| MenuState::new(Vec::new(), cx)),
            push_menu: cx.new(|cx| MenuState::new(Vec::new(), cx)),
            rebase: crate::settings::get(cx).pull == crate::settings::PullSetting::Rebase,
            force: DialogHandle::new(false),
            force_requests: Vec::new(),
            last_force: None,
            stack: Vec::new(),
            stack_task: None,
            notice: None,
            push_after: None,
            push_after_request: None,
            last_with_options: None,
            options: DialogHandle::new(false),
            options_request: None,
            options_picked: PushChoices::default(),
            options_more: None,
            _events: events,
        };
        this.load_stack(cx);
        this.rebuild_menus(cx);
        this
    }

    #[must_use]
    pub fn stack(&self) -> &[PushRequest] {
        &self.stack
    }

    /// Finds the branches stacked under the current one, in the background.
    fn load_stack(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let Head::Branch { name, .. } = &snapshot.head else {
            self.stack.clear();
            return;
        };
        let name = name.clone();
        // Stack pushes go to upstreams, so not for a branch that pushes
        // somewhere else.
        let pushes_elsewhere = snapshot
            .branches
            .iter()
            .any(|b| b.name == name && b.push.is_some());
        let Some(onto) = main_base(snapshot, &name).filter(|_| !pushes_elsewhere) else {
            self.stack.clear();
            return;
        };
        // A stack is only worth pushing when some remote copy differs.
        let differs = snapshot
            .branches
            .iter()
            .filter_map(|b| b.upstream.as_ref())
            .any(|u| !u.gone && (u.ahead > 0 || u.behind > 0));
        if upstream_request(snapshot, &name).is_none() || !differs {
            self.stack.clear();
            return;
        }
        // Only the refs, not the whole snapshot with every change.
        let (branches, remotes) = (snapshot.branches.clone(), snapshot.remotes.clone());
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let name = name.clone();
            async move { repository.branch_stack(&name, &onto) }
        });
        self.stack_task = Some(cx.spawn(async move |this, cx| {
            let stack = task.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.stack = stack_pushes(&branches, &remotes, &name, &stack);
                this.rebuild_menus(cx);
                cx.notify();
            });
        }));
    }

    fn snapshot<'a>(&self, cx: &'a gpui_kit::App) -> Option<&'a Snapshot> {
        self.model.read(cx).snapshot()
    }

    pub fn fetch(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        self.model.update(cx, |model, cx| {
            model.run_network(
                "Fetch all remotes",
                |repository, progress, cancel| {
                    repository.fetch(None, true, Some(progress), Some(cancel))
                },
                cx,
            );
        });
    }

    /// Pulls, then pushes once the pull lands: the fix for a push the
    /// remote rejected because it has commits this branch lacks.
    pub fn pull_then_push(&mut self, cx: &mut Context<Self>) {
        // Repeats a refused push with options, options and all.
        let target = self.plan_target(cx);
        let again = self
            .last_with_options
            .clone()
            .filter(|r| target.as_ref() == Some(&(r.remote.clone(), r.branch.clone())));
        let name = self.pull(cx);
        self.push_after = Some(name);
        self.push_after_request = again;
    }

    /// The remote and branch a plain push of the current branch goes to.
    fn plan_target(&self, cx: &gpui_kit::App) -> Option<(String, String)> {
        match self.snapshot(cx).map(PushPlan::from_snapshot)? {
            PushPlan::Upstream(r) => Some((r.remote, r.branch)),
            _ => None,
        }
    }

    /// Pushes the last push with options again, without its options, after
    /// the remote refused them.
    pub fn push_without_options(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.last_with_options.take() {
            self.run_push(request.with_options(Vec::new()), cx);
        }
    }

    /// The plain push of the current branch, as Push makes it.
    fn current_push(&self, cx: &gpui_kit::App) -> Option<PushRequest> {
        match self.snapshot(cx).map(PushPlan::from_snapshot)? {
            PushPlan::Upstream(request) => Some(request),
            PushPlan::Publish { branch, remotes } => {
                Some(PushRequest::new(remotes[0].clone(), branch).set_upstream())
            }
            PushPlan::Unavailable(_) => None,
        }
    }

    /// Pushes the submodule commits the current branch points to, then
    /// the branch, after a push stopped because no remote had them.
    pub fn push_submodules_first(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.current_push(cx) else {
            return;
        };
        self.last_with_options = None;
        self.last_force = None;
        let name = format!(
            "Push submodules, then {} to {}",
            request.branch, request.remote
        );
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    repository.push_submodules(
                        &request.branch,
                        Some(progress.clone()),
                        Some(cancel.clone()),
                    )?;
                    let pushing = crate::ci_notify::pushing(repository, &request);
                    repository.push(&request, Some(progress), Some(cancel))?;
                    crate::ci_notify::record_push(pushing);
                    Ok(())
                },
                cx,
            );
        });
    }

    /// Pushes the current branch even though it points at submodule
    /// commits no remote has, after pushing them couldn't be done.
    pub fn push_skipping_submodules(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.current_push(cx) {
            self.run_push(request.skipping_submodule_check(), cx);
        }
    }

    /// Whether the current branch can be pushed, for the submodule
    /// actions.
    #[must_use]
    pub fn can_push_current(&self, cx: &gpui_kit::App) -> bool {
        self.current_push(cx).is_some()
    }

    /// Whether the last push sent options, so Push Without Options has
    /// something to repeat.
    #[must_use]
    pub fn can_push_without_options(&self) -> bool {
        self.last_with_options.is_some()
    }

    /// Pulls the current branch's upstream; returns the operation's name.
    pub fn pull(&mut self, cx: &mut Context<Self>) -> SharedString {
        self.notice = None;
        self.push_after = None;
        self.push_after_request = None;
        let mode = if self.rebase {
            PullMode::Rebase
        } else if crate::settings::get(cx).pull == crate::settings::PullSetting::FastForwardOnly {
            PullMode::FastForwardOnly
        } else {
            PullMode::Merge
        };
        let name = match mode {
            PullMode::Rebase => "Pull with rebase",
            PullMode::FastForwardOnly => "Pull (fast-forward only)",
            PullMode::Merge => "Pull",
        };
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    repository.pull(mode, Some(progress), Some(cancel))
                },
                cx,
            );
        });
        name.into()
    }

    fn run_push(&mut self, request: PushRequest, cx: &mut Context<Self>) {
        self.last_with_options = (!request.options.is_empty()).then(|| request.clone());
        let name = format!(
            "{} {} to {}",
            if request.force {
                "Force push"
            } else if request.set_upstream {
                "Publish"
            } else {
                "Push"
            },
            request.branch,
            request.remote
        );
        self.last_force = (request.force && request.overwrite.is_none()).then(|| request.clone());
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    let pushing = crate::ci_notify::pushing(repository, &request);
                    repository.push(&request, Some(progress), Some(cancel))?;
                    crate::ci_notify::record_push(pushing);
                    Ok(())
                },
                cx,
            );
        });
    }

    /// Pushes the current branch, publishing it to the first remote
    /// (`origin` when there is one) when it has no upstream. Returns why
    /// nothing was pushed.
    pub fn push(&mut self, cx: &mut Context<Self>) -> Option<&'static str> {
        let plan = self.snapshot(cx).map(PushPlan::from_snapshot)?;
        match plan {
            PushPlan::Upstream(request) => self.run_push(request, cx),
            PushPlan::Publish { branch, remotes } => {
                self.run_push(
                    PushRequest::new(remotes[0].clone(), branch).set_upstream(),
                    cx,
                );
            }
            PushPlan::Unavailable(reason) => return Some(reason),
        }
        None
    }

    /// Opens Push with Options for `request`.
    pub fn choose_push_options(
        &mut self,
        request: PushRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.options_more.is_none() {
            let more = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(3)
                    .placeholder("Other options, one per line, as key=value")
            });
            // Redraws as the options are typed, for the Push button.
            cx.subscribe(&more, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
            self.options_more = Some(more);
        }
        // The picks and typed options stay from last time, so a push that
        // failed can be tried again as it was.
        self.options_request = Some(request);
        self.options.open(window, cx);
        cx.notify();
    }

    /// Push with Options' Push: pushes with the options picked.
    pub fn push_with_picked_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options.close(window, cx);
        let options = self.picked_options(cx);
        if let Some(request) = self.options_request.take()
            && !options.is_empty()
        {
            self.run_push(request.with_options(options), cx);
        }
    }

    /// Whether `remote` is on GitLab, whose push options get checkboxes.
    fn on_gitlab(&self, remote: &str, cx: &gpui_kit::App) -> bool {
        self.snapshot(cx)
            .and_then(|snapshot| crate::web::remote_web(snapshot, remote, cx))
            .is_some_and(|web| web.kind == bonsai_providers::ProviderKind::GitLab)
    }

    /// The push options picked in Push with Options.
    fn picked_options(&self, cx: &gpui_kit::App) -> Vec<String> {
        let more = self
            .options_more
            .as_ref()
            .map_or_default(|more| more.read(cx).value().to_string());
        // The checkboxes only show for GitLab; picks kept from a GitLab
        // remote don't go to another.
        let gitlab = self
            .options_request
            .as_ref()
            .is_some_and(|r| self.on_gitlab(&r.remote, cx));
        let picked = if gitlab {
            self.options_picked
        } else {
            PushChoices::default()
        };
        picked.options(&more)
    }

    /// Asks before a force push with lease to the upstream, or to the
    /// remote the branch pushes to once it has a copy there.
    pub fn confirm_force_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_first_push(cx) {
            return;
        }
        if let Some(PushPlan::Upstream(request)) = self.snapshot(cx).map(PushPlan::from_snapshot) {
            self.force_requests = vec![request.force_with_lease()];
            self.force.open(window, cx);
        }
    }

    /// Asks before a force push that drops the upstream's commits this
    /// branch never took in, after a lease stopped one. It overwrites only
    /// the upstream commit Bonsai shows now, so newer pushes still stop it.
    pub fn confirm_overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((request, oid)) = self.overwrite_target(cx) else {
            return;
        };
        self.force_requests = vec![request.overwriting(oid)];
        self.force.open(window, cx);
    }

    /// The force push Overwrite… would repeat, and the remote commit it
    /// would replace: only after a single-branch force push, and only while
    /// that branch is still behind its remote branch.
    pub fn overwrite_target(&self, cx: &gpui_kit::App) -> Option<(PushRequest, String)> {
        let request = self.last_force.clone()?;
        let snapshot = self.snapshot(cx)?;
        let target = format!(
            "{}/{}",
            request.remote,
            request.remote_branch.as_deref().unwrap_or(&request.branch)
        );
        let oid = snapshot
            .remote_branches
            .iter()
            .find(|b| format!("{}/{}", b.remote, b.name) == target)
            .map(|b| b.oid.as_str().to_owned())?;
        (self.behind(&request.branch, cx) > 0).then_some((request, oid))
    }

    /// How many commits `branch` doesn't have from where it pushes: the
    /// upstream, or the remote it pushes to instead.
    fn behind(&self, branch: &str, cx: &gpui_kit::App) -> u32 {
        self.snapshot(cx)
            .and_then(|snapshot| snapshot.branches.iter().find(|b| b.name == branch))
            .and_then(Branch::outgoing)
            .map_or(0, |u| u.behind)
    }

    /// Whether the current branch pushes to a remote other than its
    /// upstream's, as to a fork.
    #[must_use]
    pub fn pushes_elsewhere(&self, cx: &gpui_kit::App) -> bool {
        self.snapshot(cx)
            .and_then(|s| s.branches.iter().find(|b| b.is_head))
            .is_some_and(|b| b.push.is_some())
    }

    /// The remote the current branch pushes to instead of its upstream's,
    /// when Bonsai has no copy of the branch from there: never pushed, or
    /// pushed from elsewhere and not fetched since.
    #[must_use]
    pub fn unfetched_push_remote(&self, cx: &gpui_kit::App) -> Option<String> {
        self.snapshot(cx)
            .and_then(|s| s.branches.iter().find(|b| b.is_head))
            .and_then(|b| b.push.as_ref())
            .filter(|p| p.tracking.is_none())
            .map(|p| p.remote.clone())
    }

    /// Fetches one remote.
    pub fn fetch_remote(&mut self, remote: String, cx: &mut Context<Self>) {
        self.notice = None;
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Fetch {remote}"),
                move |repository, progress, cancel| {
                    repository.fetch(Some(&remote), true, Some(progress), Some(cancel))
                },
                cx,
            );
        });
    }

    /// Whether the current branch pushes to a remote other than its
    /// upstream's that has no copy of it yet: nothing to lease against,
    /// so no force push.
    fn awaits_first_push(&self, cx: &gpui_kit::App) -> bool {
        self.snapshot(cx)
            .and_then(|s| s.branches.iter().find(|b| b.is_head))
            .and_then(|b| b.push.as_ref())
            .is_some_and(|p| p.tracking.is_none())
    }

    /// Asks before force pushing every branch of the current stack.
    pub fn confirm_stack_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.stack.is_empty() {
            self.force_requests = self.stack.clone();
            self.force.open(window, cx);
        }
    }

    /// Pushes to several remotes one after another, trying every one even
    /// when one refuses, and reports the ones that failed.
    pub fn push_everywhere(&mut self, requests: Vec<PushRequest>, cx: &mut Context<Self>) {
        let Some(first) = requests.first() else {
            return;
        };
        let name = match requests.as_slice() {
            [one] => format!("Push {} to {}", one.branch, one.remote),
            _ => format!("Push {} to {} remotes", first.branch, requests.len()),
        };
        self.last_force = None;
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    let mut failed = Vec::new();
                    let mut pushed = 0;
                    for request in &requests {
                        let pushing = crate::ci_notify::pushing(repository, request);
                        let result = if cancel.is_cancelled() {
                            Err(bonsai_git::Error::Cancelled)
                        } else {
                            repository.push(request, Some(progress.clone()), Some(cancel.clone()))
                        };
                        match result {
                            Ok(()) => {
                                crate::ci_notify::record_push(pushing);
                                pushed += 1;
                            }
                            Err(bonsai_git::Error::Cancelled) if pushed == 0 => {
                                return Err(bonsai_git::Error::Cancelled);
                            }
                            Err(bonsai_git::Error::Cancelled) => {
                                return Err(bonsai_git::Error::Refused(format!(
                                    "Stopped after pushing to {pushed} of {} remotes.",
                                    requests.len()
                                )));
                            }
                            // The full explanation, with what the server said.
                            Err(error) => failed.push(format!("{}: {error}", request.remote)),
                        }
                    }
                    match failed.as_slice() {
                        [] => Ok(()),
                        [one] if requests.len() == 1 => {
                            Err(bonsai_git::Error::Refused(one.clone()))
                        }
                        _ => Err(bonsai_git::Error::Refused(format!(
                            "Pushed to {} of {} remotes.\n{}",
                            requests.len() - failed.len(),
                            requests.len(),
                            failed.join("\n")
                        ))),
                    }
                },
                cx,
            );
        });
    }

    /// Force pushes several branches in one atomic push.
    pub fn push_stack(&mut self, requests: Vec<PushRequest>, cx: &mut Context<Self>) {
        let Some(first) = requests.first() else {
            return;
        };
        let name = format!("Force push {} branches to {}", requests.len(), first.remote);
        self.last_force = None;
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    let pushing: Vec<_> = requests
                        .iter()
                        .map(|request| crate::ci_notify::pushing(repository, request))
                        .collect();
                    repository.push_branches(&requests, Some(progress), Some(cancel))?;
                    pushing.into_iter().for_each(crate::ci_notify::record_push);
                    Ok(())
                },
                cx,
            );
        });
    }

    fn rebuild_menus(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let upstream = self.snapshot(cx).and_then(|snapshot| match &snapshot.head {
            Head::Branch { name, .. } => snapshot
                .branches
                .iter()
                .find(|b| b.name == *name)
                .and_then(|b| b.upstream.as_ref())
                .map(|u| u.name.clone()),
            Head::Detached { .. } => None,
        });
        let mut pull = Vec::new();
        if let Some(upstream) = upstream {
            pull.push(
                MenuItem::new("sync.pull.now", format!("Pull from {upstream}"))
                    .icon(LucideIcon::ArrowDown)
                    .on_click(with(&this, |bar, _, cx| {
                        bar.pull(cx);
                    })),
            );
            pull.push(
                MenuItem::new("sync.pull.last", "Show What the Last Pull Brought In")
                    .icon(LucideIcon::ArrowDownToLine)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::commands::ShowLastPull), cx);
                    }),
            );
            pull.push(MenuItem::separator());
        }
        pull.push(
            MenuItem::new("sync.pull.merge", "Merge When Diverged")
                .radio(!self.rebase)
                .description("Keep both histories, joined by a merge commit")
                .icon(LucideIcon::GitMerge)
                .on_click(set_rebase(&this, false)),
        );
        pull.push(
            MenuItem::new("sync.pull.rebase", "Rebase When Diverged")
                .radio(self.rebase)
                .description("Replay your commits on top, for a straight history")
                .icon(LucideIcon::GitCommitVertical)
                .on_click(set_rebase(&this, true)),
        );
        self.pull_menu
            .update(cx, |menu, cx| menu.set_items(pull, cx));

        let plan = self.snapshot(cx).map(PushPlan::from_snapshot);
        let mut push = Vec::new();
        match plan {
            Some(PushPlan::Upstream(request)) => {
                let target = format!(
                    "{}/{}",
                    request.remote,
                    request.remote_branch.as_deref().unwrap_or(&request.branch)
                );
                let others: Vec<String> = self.snapshot(cx).map_or_default(|s| {
                    s.remotes
                        .iter()
                        .map(|r| r.name.clone())
                        .filter(|r| *r != request.remote)
                        .collect()
                });
                let branch = request.branch.clone();
                let upstream = request.clone();
                // A branch that pushes somewhere other than it pulls from
                // says both, and when it isn't there yet.
                let head = self
                    .snapshot(cx)
                    .and_then(|s| s.branches.iter().find(|b| b.is_head));
                let elsewhere = head.and_then(|b| Some((b.push.as_ref()?, b.upstream.as_ref()?)));
                let first_push = self.awaits_first_push(cx);
                let mut to_target =
                    MenuItem::new("sync.push.upstream", format!("Push to {target}"))
                        .icon(LucideIcon::ArrowUp)
                        .on_click(with(&this, move |bar, _, cx| {
                            bar.run_push(upstream.clone(), cx);
                        }));
                if let Some((push, pulls)) = elsewhere {
                    to_target = to_target.description(if push.tracking.is_none() {
                        format!("A new branch there; pulls still come from {}", pulls.name)
                    } else {
                        format!("Pulls come from {}", pulls.name)
                    });
                }
                push.push(to_target);
                let with_options = request.clone();
                let gitlab = self.on_gitlab(&request.remote, cx);
                push.push(
                    MenuItem::new("sync.push.options", "Push with Options…")
                        .description(if gitlab {
                            "Skip CI, open a merge request, and the like"
                        } else {
                            "Send push options to the server"
                        })
                        .icon(LucideIcon::SlidersHorizontal)
                        .on_click(with(&this, move |bar, window, cx| {
                            bar.choose_push_options(with_options.clone(), window, cx);
                        })),
                );
                // Mirrors: the same branch name on each other remote, without
                // changing the upstream.
                for (i, remote) in others.iter().enumerate() {
                    let mirror = PushRequest::new(remote.clone(), branch.clone());
                    push.push(
                        MenuItem::new(
                            SharedString::from(format!("sync.push.other.{i}")),
                            format!("Push to {remote}/{branch}"),
                        )
                        .icon(LucideIcon::Upload)
                        .on_click(with(&this, move |bar, _, cx| {
                            // Not run_push: a refusal here names the remote,
                            // and Pull and Push would only fix the upstream.
                            bar.push_everywhere(vec![mirror.clone()], cx);
                        })),
                    );
                }
                if !others.is_empty() {
                    let mut requests = vec![request.clone()];
                    requests.extend(
                        others
                            .iter()
                            .map(|remote| PushRequest::new(remote.clone(), branch.clone())),
                    );
                    push.push(
                        MenuItem::new(
                            "sync.push.all",
                            format!("Push to All {} Remotes", requests.len()),
                        )
                        .description(
                            requests
                                .iter()
                                .map(|r| r.remote.as_str())
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                        .icon(LucideIcon::Network)
                        .on_click(with(&this, move |bar, _, cx| {
                            bar.push_everywhere(requests.clone(), cx);
                        })),
                    );
                }
                push.push(MenuItem::separator());
                push.push(
                    MenuItem::new("sync.push.force", "Force Push with Lease…")
                        .disabled(first_push)
                        .icon(LucideIcon::TriangleExclamationPoint)
                        .on_click(with(&this, |bar, window, cx| {
                            bar.confirm_force_push(window, cx);
                        })),
                );
                if !self.stack.is_empty() {
                    push.push(
                        MenuItem::new(
                            "sync.push.stack",
                            format!("Force Push Stack ({} Branches)…", self.stack.len()),
                        )
                        .description("Every branch stacked under this one, in one push")
                        .icon(LucideIcon::Layers)
                        .on_click(with(&this, |bar, window, cx| {
                            bar.confirm_stack_push(window, cx);
                        })),
                    );
                }
            }
            Some(PushPlan::Publish { branch, remotes }) => {
                let first = PushRequest::new(remotes[0].clone(), branch.clone()).set_upstream();
                let publish_options =
                    MenuItem::new("sync.publish.options", "Publish with Options…")
                        .description(if self.on_gitlab(&remotes[0], cx) {
                            format!(
                                "To {}: skip CI, open a merge request, and the like",
                                remotes[0]
                            )
                        } else {
                            format!("To {}, sending push options to the server", remotes[0])
                        })
                        .icon(LucideIcon::SlidersHorizontal)
                        .on_click(with(&this, move |bar, window, cx| {
                            bar.choose_push_options(first.clone(), window, cx);
                        }));
                for (i, remote) in remotes.into_iter().enumerate() {
                    let request = PushRequest::new(remote.clone(), branch.clone()).set_upstream();
                    push.push(
                        MenuItem::new(
                            SharedString::from(format!("sync.publish.{i}")),
                            format!("Publish {branch} to {remote}"),
                        )
                        .icon(LucideIcon::Upload)
                        .on_click(with(&this, move |bar, _, cx| {
                            bar.run_push(request.clone(), cx);
                        })),
                    );
                }
                push.push(MenuItem::separator());
                push.push(publish_options);
            }
            Some(PushPlan::Unavailable(reason)) => {
                push.push(MenuItem::new("sync.push.unavailable", reason).disabled(true));
            }
            None => {}
        }
        self.push_menu
            .update(cx, |menu, cx| menu.set_items(push, cx));
    }

    fn render_force(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let target = |r: &PushRequest| {
            format!(
                "{}/{}",
                r.remote,
                r.remote_branch.as_deref().unwrap_or(&r.branch)
            )
        };
        let (title, body) = match self.force_requests.as_slice() {
            [] => (String::new(), String::new()),
            [one] if one.overwrite.is_some() => {
                let behind = self.behind(&one.branch, cx);
                (
                    format!("Overwrite {}?", target(one)),
                    format!(
                        "{} on {} {} not in your branch. Force pushing deletes {} from the remote. If anyone pushes again first, the push stops instead.",
                        match behind {
                            0 => "Some commits".to_owned(),
                            1 => "1 commit".to_owned(),
                            n => format!("{n} commits"),
                        },
                        target(one),
                        if behind == 1 { "is" } else { "are" },
                        if behind == 1 { "it" } else { "them" },
                    ),
                )
            }
            [one] => (
                format!("Force push to {}?", target(one)),
                "This replaces the remote branch with yours. If the remote has commits your branch never took in, even ones already fetched, the push stops instead of deleting them.".to_owned(),
            ),
            many => (
                format!("Force push {} stacked branches?", many.len()),
                format!(
                    "This replaces {} on the remote with your branches, all at once or not at all. If any remote branch has commits yours never took in, nothing is pushed.",
                    join(&many.iter().map(target).collect::<Vec<_>>())
                ),
            ),
        };
        let popup = confirm::popup("sync.force", title, body, cx).child(
            Confirm::new(
                "sync.force",
                if self.force_requests.len() > 1 {
                    "Force Push All"
                } else if self.force_requests.iter().any(|r| r.overwrite.is_some()) {
                    "Overwrite"
                } else {
                    "Force Push"
                },
                |this: &mut Self, window, cx| {
                    this.force_requests.clear();
                    this.force.close(window, cx);
                },
                |this, window, cx| {
                    this.force.close(window, cx);
                    let mut requests = std::mem::take(&mut this.force_requests);
                    match requests.len() {
                        0 => {}
                        1 => {
                            let request = requests.remove(0);
                            this.run_push(request, cx);
                        }
                        _ => this.push_stack(requests, cx),
                    }
                },
            )
            .footer(cx),
        );
        dialog("sync.force", &self.force, popup, window, cx)
    }
}

impl SyncBar {
    /// Push with Options: GitLab's common options as checkboxes, then any
    /// others, one per line.
    fn render_options(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let Some(request) = self.options_request.clone() else {
            return dialog(
                "sync.options",
                &self.options,
                div().into_any_element(),
                window,
                cx,
            );
        };
        let target = format!(
            "{}/{}",
            request.remote,
            request.remote_branch.as_deref().unwrap_or(&request.branch)
        );
        let gitlab = self.on_gitlab(&request.remote, cx);
        let publish = request.set_upstream;
        let title = if publish {
            format!("Publish {} with Options", request.branch)
        } else {
            format!("Push to {target} with Options")
        };
        let body = if gitlab {
            format!(
                "GitLab acts on these options as {} lands.",
                if publish { "the branch" } else { "the push" }
            )
        } else {
            format!(
                "Push options ask the server to do something with this push, as GitLab and Gerrit do. Other servers may ignore them, or refuse the push if {} doesn't accept them.",
                request.remote
            )
        };
        let picked = self.options_picked;
        let check = |id: &'static str,
                     label: &'static str,
                     on: bool,
                     enabled: bool,
                     set: fn(&mut PushChoices, bool),
                     cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_sm()
                .when(!enabled, |this| this.opacity(0.5))
                .child(
                    Checkbox::new(id)
                        .checked(on && enabled)
                        .disabled(!enabled)
                        .aria_label(label)
                        .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                            set(&mut this.options_picked, *checked);
                            cx.notify();
                        })),
                )
                .child(label)
        };
        let mut fields = div().flex().flex_col().gap(px(8.));
        if gitlab {
            fields = fields
                .child(check(
                    "sync.options.skip_ci",
                    "Skip the branch pipeline",
                    picked.skip_ci,
                    true,
                    |p, on| p.skip_ci = on,
                    cx,
                ))
                .child(check(
                    "sync.options.merge_request",
                    "Open a merge request",
                    picked.merge_request,
                    true,
                    |p, on| p.merge_request = on,
                    cx,
                ))
                .child(
                    div()
                        .pl(px(24.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(check(
                            "sync.options.draft",
                            "As a draft",
                            picked.draft,
                            picked.merge_request,
                            |p, on| p.draft = on,
                            cx,
                        ))
                        .child(check(
                            "sync.options.auto_merge",
                            "Merge when the pipeline succeeds",
                            picked.auto_merge,
                            picked.merge_request && !picked.skip_ci,
                            |p, on| p.auto_merge = on,
                            cx,
                        ))
                        .child(check(
                            "sync.options.delete_branch",
                            "Delete the branch once merged",
                            picked.delete_branch,
                            picked.merge_request,
                            |p, on| p.delete_branch = on,
                            cx,
                        )),
                );
        }
        if let Some(more) = &self.options_more {
            fields = fields.child(Textarea::new(more).aria_label("More push options"));
        }
        // An up-to-date push sends nothing, so the server never sees the
        // options.
        let up_to_date = !publish
            && self
                .snapshot(cx)
                .and_then(|s| s.branches.iter().find(|b| b.name == request.branch))
                .and_then(Branch::outgoing)
                .is_some_and(|u| u.ahead == 0);
        let ready = !up_to_date && !self.picked_options(cx).is_empty();
        let popup = confirm::popup("sync.options", title, body, cx)
            .child(fields)
            .when(!ready, |this| {
                this.child(div().text_xs().text_color(c.muted_foreground).child(
                    if up_to_date {
                        format!("{target} already has every commit, so a push would send nothing and the server would never see the options. Commit first.")
                    } else {
                        "Pick or type at least one option.".to_owned()
                    },
                ))
            })
            .child(
                Confirm::new(
                    "sync.options",
                    if publish { "Publish" } else { "Push" },
                    |this: &mut Self, window, cx| {
                        this.options_request = None;
                        this.options.close(window, cx);
                    },
                    Self::push_with_picked_options,
                )
                .destructive(false)
                .enabled(ready)
                .footer(cx),
            );
        dialog("sync.options", &self.options, popup, window, cx)
    }
}

fn with(
    this: &WeakEntity<SyncBar>,
    f: impl Fn(&mut SyncBar, &mut Window, &mut Context<SyncBar>) + 'static,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    let this = this.clone();
    move |_, window, cx| {
        let _ = this.update(cx, |bar, cx| f(bar, window, cx));
    }
}

fn set_rebase(
    this: &WeakEntity<SyncBar>,
    rebase: bool,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    with(this, move |bar, _, cx| {
        bar.rebase = rebase;
        bar.rebuild_menus(cx);
        cx.notify();
    })
}

/// `a, b and c`.
fn join(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn plural(n: u32) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A button and its options menu, drawn as one control.
fn split(button: impl IntoElement, menu: impl IntoElement) -> impl IntoElement {
    div().flex().items_center().child(button).child(menu)
}

impl Render for SyncBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let model = self.model.read(cx);
        let running = model.running().cloned();
        let progress = model.progress();
        let can_cancel = model.can_cancel();
        let head = model.snapshot().and_then(|s| match &s.head {
            Head::Branch { name, .. } => s.branches.iter().find(|b| b.name == *name),
            Head::Detached { .. } => None,
        });
        // Pull counts what's new upstream; Push what's not where it pushes.
        // Before the first push there, everything not upstream is unsent.
        let ahead = head
            .and_then(|b| b.outgoing().or(b.upstream.as_ref()))
            .map_or(0, |u| u.ahead);
        let behind = head
            .and_then(|b| b.upstream.as_ref())
            .map_or(0, |u| u.behind);
        let icon = |name: LucideIcon| lucide(name).size(px(14.)).text_color(c.foreground);
        let count = |n: u32| {
            (n > 0).then(|| {
                div()
                    .px(px(5.))
                    .rounded(px(8.))
                    .bg(c.primary)
                    .text_color(c.primary_foreground)
                    .text_xs()
                    .child(n.to_string())
            })
        };
        let chevron = || {
            lucide(LucideIcon::ChevronDown)
                .size(px(12.))
                .text_color(c.muted_foreground)
        };
        let busy = running.is_some();
        let no_remote = self.snapshot(cx).is_some_and(|s| s.remotes.is_empty());
        // A branch with no upstream yet is published, not pushed.
        let publish = self
            .snapshot(cx)
            .map(PushPlan::from_snapshot)
            .is_some_and(|plan| matches!(plan, PushPlan::Publish { .. }));

        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .when_some(self.notice.filter(|_| !busy), |this, notice| {
                this.child(
                    div()
                        .mr(px(8.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(notice),
                )
            })
            .when_some(running, |this, running| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .mr(px(8.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(progress.as_ref().map_or_else(
                            || format!("{running}…"),
                            |p| format!("{running}: {}", p.phase),
                        ))
                        .when_some(progress.and_then(|p| p.percent), |this, percent| {
                            this.child(
                                div().w(px(80.)).child(
                                    Progress::new("sync.progress").value(f64::from(percent)),
                                ),
                            )
                        })
                        .when(can_cancel, |this| {
                            this.child(
                                Button::new("sync.cancel")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Xs)
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.model.update(cx, |model, _| model.cancel_running());
                                    })),
                            )
                        }),
                )
            })
            .when(no_remote, |this| {
                // Nothing to fetch from or push to yet: the one thing to
                // do is put the repository somewhere.
                this.child(
                    bar_button(
                        "sync.publish",
                        "Put this repository on GitHub, GitLab, Bitbucket or Gitea",
                        busy,
                        &theme,
                    )
                    .child(icon(LucideIcon::CloudUpload))
                    .child("Publish Repository")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::commands::PublishRepository), cx);
                    }),
                )
            })
            .when(!no_remote, |this| {
                this.child(
                    bar_button("sync.fetch", "Fetch all remotes (⌥⌘F)", busy, &theme)
                        .child(icon(LucideIcon::RefreshCw))
                        .child("Fetch")
                        .on_click(cx.listener(|this, _, _, cx| this.fetch(cx))),
                )
                .child(split(
                    bar_button(
                        "sync.pull",
                        if behind > 0 {
                            format!("Pull {behind} commit{} (⌥⌘L)", plural(behind))
                        } else {
                            "Pull (⌥⌘L)".to_owned()
                        },
                        busy,
                        &theme,
                    )
                    .child(icon(LucideIcon::ArrowDown))
                    .child(if self.rebase { "Pull (Rebase)" } else { "Pull" })
                    .children(count(behind))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pull(cx);
                    })),
                    Menu::new(&self.pull_menu, "Pull options")
                        .trigger_style_with(ghost_trigger(&theme, ButtonSize::IconSm))
                        .trigger(chevron()),
                ))
                .child(split(
                    bar_button(
                        "sync.push",
                        if ahead > 0 {
                            format!("Push {ahead} commit{} (⌥⌘P)", plural(ahead))
                        } else {
                            "Push (⌥⌘P)".to_owned()
                        },
                        busy,
                        &theme,
                    )
                    .child(icon(if publish {
                        LucideIcon::Upload
                    } else {
                        LucideIcon::ArrowUp
                    }))
                    .child(if publish { "Publish Branch" } else { "Push" })
                    .children(count(ahead))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.notice = this.push(cx);
                        cx.notify();
                    })),
                    Menu::new(&self.push_menu, "Push options")
                        .trigger_style_with(ghost_trigger(&theme, ButtonSize::IconSm))
                        .trigger(chevron()),
                ))
            })
            .child(self.render_force(window, cx))
            .child(self.render_options(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Branch, Git, Oid, Remote, Repository, Tracking};
    use gpui_kit::TestAppContext;

    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let g = Git::locate(None).unwrap();
        g.run(&g.command(args.iter().copied()).cwd(dir)).unwrap();
    }

    #[test]
    fn push_choices_become_options() {
        let none = PushChoices::default();
        assert_eq!(none.options(" \n\n"), Vec::<String>::new());
        let all = PushChoices {
            skip_ci: true,
            merge_request: false,
            draft: true,
            auto_merge: true,
            delete_branch: true,
        };
        // The merge request's own options need the merge request.
        assert_eq!(all.options(""), ["ci.skip"]);
        // Quotes as GitLab's docs write them are taken off.
        assert_eq!(
            none.options("merge_request.title=\"My title\"\nx='y'\nz=\"\nw=\"a"),
            ["merge_request.title=My title", "x=y", "z=\"", "w=\"a"]
        );
        let all = PushChoices {
            merge_request: true,
            ..all
        };
        assert!(
            PushChoices {
                skip_ci: false,
                ..all
            }
            .options("")
            .contains(&"merge_request.merge_when_pipeline_succeeds".to_owned())
        );
        assert_eq!(
            all.options("  merge_request.label=docs \n\ntopic=x"),
            [
                // No merging when the pipeline succeeds: there's none.
                "ci.skip",
                "merge_request.create",
                "merge_request.draft",
                "merge_request.remove_source_branch",
                "merge_request.label=docs",
                "topic=x",
            ]
        );
    }

    #[gpui_kit::test]
    fn pushes_with_typed_options(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        git(
            remote.path(),
            &["config", "receive.advertisePushOptions", "true"],
        );
        let seen = remote.path().join("seen.txt");
        let hook = remote.path().join("hooks/pre-receive");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\necho \"$GIT_PUSH_OPTION_0\" > '{}'\n",
                seen.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(
            root,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (bar, cx) = cx.add_window_view(|_, cx| SyncBar::new(model.clone(), cx));
        cx.run_until_parked();

        bar.update_in(cx, |bar, window, cx| {
            bar.choose_push_options(
                PushRequest::new("origin", "main").set_upstream(),
                window,
                cx,
            );
        });
        let more = bar.read_with(cx, |bar, cx| {
            // Not GitLab: only the typed options.
            assert!(!bar.on_gitlab("origin", cx));
            bar.options_more.clone().unwrap()
        });
        more.update_in(cx, |more, window, cx| {
            more.set_value("topic=docs\n", window, cx);
        });
        bar.update_in(cx, SyncBar::push_with_picked_options);
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "topic=docs\n");
        model.read_with(cx, |model, _| {
            let upstream = model.snapshot().unwrap().branches[0].upstream.clone();
            assert_eq!(upstream.map(|u| u.name), Some("origin/main".into()));
        });
    }

    #[gpui_kit::test]
    fn publishes_then_pushes_to_the_upstream(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (bar, cx) = cx.add_window_view(|_, cx| SyncBar::new(model.clone(), cx));
        cx.run_until_parked();

        let reason = bar.update(cx, SyncBar::push);
        assert_eq!(reason, Some("Add a remote to push to."));

        git(
            root,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        assert_eq!(bar.update(cx, SyncBar::push), None);
        cx.run_until_parked();
        let upstream = |cx: &mut gpui_kit::VisualTestContext| {
            model.read_with(cx, |model, _| {
                model.snapshot().unwrap().branches[0]
                    .upstream
                    .as_ref()
                    .map(|u| (u.name.clone(), u.ahead))
            })
        };
        assert_eq!(upstream(cx), Some(("origin/main".into(), 0)));

        git(root, &["commit", "-q", "--allow-empty", "-m", "more"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        assert_eq!(upstream(cx), Some(("origin/main".into(), 1)));
        bar.update(cx, SyncBar::push);
        cx.run_until_parked();
        assert_eq!(upstream(cx), Some(("origin/main".into(), 0)));
        bar.update(cx, SyncBar::fetch);
        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            assert!(model.running().is_none());
            assert!(model.progress().is_none());
        });
    }

    #[gpui_kit::test]
    fn force_pushes_a_rebased_stack(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Bonsai"),
            ("user.email", "bonsai@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        let remote_path = remote.path().to_str().unwrap();
        git(root, &["remote", "add", "origin", remote_path]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(root, &["push", "-q", "-u", "origin", "main"]);
        git(root, &["switch", "-q", "-c", "part-1"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "part 1"]);
        git(root, &["push", "-q", "-u", "origin", "part-1"]);
        git(root, &["switch", "-q", "-c", "part-2"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "part 2"]);
        git(root, &["push", "-q", "-u", "origin", "part-2"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (bar, cx) = cx.add_window_view(|_, cx| SyncBar::new(model.clone(), cx));
        cx.run_until_parked();
        // Nothing to push yet.
        bar.read_with(cx, |bar, _| assert_eq!(bar.stack(), &[] as &[PushRequest]));

        git(root, &["switch", "-q", "main"]);
        git(
            root,
            &["commit", "-q", "--allow-empty", "-m", "main moves on"],
        );
        git(root, &["push", "-q", "origin", "main"]);
        git(root, &["switch", "-q", "part-2"]);
        git(root, &["rebase", "-q", "--update-refs", "main"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        let stack = bar.read_with(cx, |bar, _| bar.stack().to_vec());
        let names: Vec<&str> = stack.iter().map(|r| r.branch.as_str()).collect();
        assert_eq!(names, ["part-1", "part-2"]);
        assert!(stack.iter().all(|r| r.force && r.remote == "origin"));

        bar.update(cx, |bar, cx| bar.push_stack(stack, cx));
        cx.run_until_parked();
        let tip = |dir: &std::path::Path, rev: &str| {
            let g = Git::locate(None).unwrap();
            g.run(&g.command(["rev-parse", rev]).cwd(dir))
                .unwrap()
                .stdout_lossy()
        };
        assert_eq!(tip(remote.path(), "part-1"), tip(root, "part-1"));
        assert_eq!(tip(remote.path(), "part-2"), tip(root, "part-2"));
        bar.read_with(cx, |bar, _| assert_eq!(bar.stack(), &[] as &[PushRequest]));
    }

    #[test]
    fn joins_names_in_words() {
        assert_eq!(join(&["a".into()]), "a");
        assert_eq!(join(&["a".into(), "b".into(), "c".into()]), "a, b and c");
    }

    fn snapshot(upstream: Option<&str>, remotes: &[&str]) -> Snapshot {
        Snapshot {
            head: Head::Branch {
                name: "main".into(),
                oid: Some(Oid::new("a".repeat(40))),
            },
            changes: Vec::new(),
            branches: vec![Branch {
                name: "main".into(),
                oid: Oid::new("a".repeat(40)),
                is_head: true,
                push: None,
                upstream: upstream.map(|name| Tracking {
                    name: name.into(),
                    gone: false,
                    ahead: 1,
                    behind: 0,
                }),
            }],
            remote_branches: Vec::new(),
            tags: Vec::new(),
            remotes: remotes
                .iter()
                .map(|name| Remote {
                    name: (*name).into(),
                    fetch_url: None,
                    push_url: None,
                    more_push_urls: 0,
                    renamed_default_from: None,
                })
                .collect(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            operation: None,
            resolved_conflicts: Vec::new(),
            descriptions: std::collections::BTreeMap::new(),
            push_default: None,
            remote_heads: std::collections::BTreeMap::new(),
            hidden: Vec::new(),
            skipped: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            edits: 0,
        }
    }

    #[test]
    fn pushes_go_to_the_upstream_or_publish() {
        assert_eq!(
            PushPlan::from_snapshot(&snapshot(
                Some("team/origin/trunk"),
                &["team", "team/origin"]
            )),
            PushPlan::Upstream(PushRequest::new("team/origin", "main").to_branch("trunk"))
        );
        assert_eq!(
            PushPlan::from_snapshot(&snapshot(None, &["fork", "origin"])),
            PushPlan::Publish {
                branch: "main".into(),
                remotes: vec!["origin".into(), "fork".into()],
            }
        );
        assert!(matches!(
            PushPlan::from_snapshot(&snapshot(None, &[])),
            PushPlan::Unavailable(_)
        ));
    }

    #[test]
    fn a_branch_that_pushes_to_a_fork_pushes_there() {
        let with_push = |remote: &str| {
            let mut snapshot = snapshot(Some("origin/trunk"), &["origin", "team/fork"]);
            snapshot.branches[0].push = Some(bonsai_git::PushTarget {
                remote: remote.into(),
                branch: "main".into(),
                tracking: None,
            });
            snapshot
        };
        // The same name there, and the upstream stays.
        assert_eq!(
            PushPlan::from_snapshot(&with_push("team/fork")),
            PushPlan::Upstream(PushRequest::new("team/fork", "main"))
        );
        // `.`, a URL or a remote that's gone: to the upstream, as before.
        for odd in [".", "https://example.com/x.git", "gone"] {
            assert_eq!(
                PushPlan::from_snapshot(&with_push(odd)),
                PushPlan::Upstream(PushRequest::new("origin", "main").to_branch("trunk"))
            );
        }
        // Publishing offers the push default first.
        let mut unpublished = snapshot(None, &["fork", "origin", "zed"]);
        unpublished.push_default = Some("zed".into());
        assert_eq!(
            PushPlan::from_snapshot(&unpublished),
            PushPlan::Publish {
                branch: "main".into(),
                remotes: vec!["zed".into(), "origin".into(), "fork".into()],
            }
        );
    }
}
